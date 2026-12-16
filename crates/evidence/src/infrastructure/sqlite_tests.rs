use super::*;
use crate::domain::environment::UNSAVED_ID;

fn draft(name: &str) -> EnvironmentDraft {
    EnvironmentDraft {
        name: name.into(),
        kind: EnvironmentKind::Dev,
        ui_url: Some("https://ui.example.com".into()),
        api_url: None,
        extra_hosts: vec!["cdn.example.com".into()],
        production_enabled: false,
    }
}

fn environment(name: &str) -> Environment {
    Environment::new(UNSAVED_ID, draft(name)).unwrap()
}

fn database(dir: &tempfile::TempDir) -> std::path::PathBuf {
    dir.path().join("data/qgate.db")
}

fn open(dir: &tempfile::TempDir) -> SqliteEnvironmentStore {
    SqliteEnvironmentStore::open(database(dir)).unwrap()
}

#[test]
fn inserts_reads_updates_and_deletes_every_field() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    let id = store.insert(&environment("Dev")).unwrap();
    assert_eq!(store.get(id).unwrap(), Some(environment("Dev").with_id(id)));

    let changed = Environment::new(
        id,
        EnvironmentDraft {
            name: "Prod".into(),
            kind: EnvironmentKind::Production,
            ui_url: None,
            api_url: Some("https://api.example.com".into()),
            extra_hosts: Vec::new(),
            production_enabled: true,
        },
    )
    .unwrap();
    store.update(&changed).unwrap();
    assert_eq!(store.list().unwrap(), vec![changed.clone()]);

    store.delete(id).unwrap();
    assert_eq!(store.get(id).unwrap(), None);
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn rows_survive_reopening_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let id = open(&dir).insert(&environment("Dev")).unwrap();

    let reopened = open(&dir);
    let listed = reopened.list().unwrap();
    assert_eq!(listed, vec![environment("Dev").with_id(id)]);
}

#[test]
fn names_are_unique_case_insensitively_on_insert_and_update() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    store.insert(&environment("Dev")).unwrap();
    assert_eq!(store.insert(&environment("DEV")).unwrap_err(), EvidenceError::NameTaken);

    let other = store.insert(&environment("Staging")).unwrap();
    let clash = environment("dev").with_id(other);
    assert_eq!(store.update(&clash).unwrap_err(), EvidenceError::NameTaken);
}

#[test]
fn updating_or_deleting_a_missing_row_reports_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir);
    assert_eq!(store.update(&environment("Dev").with_id(99)).unwrap_err(), EvidenceError::NotFound);
    assert_eq!(store.delete(99).unwrap_err(), EvidenceError::NotFound);
    assert_eq!(store.get(99).unwrap(), None);
}

#[test]
fn corrupt_rows_are_reported_as_storage_errors() {
    let corrupt = [
        "INSERT INTO evidence_environments (name, kind, ui_url, api_url, extra_hosts, production_enabled)
         VALUES ('a', 'martian', 'https://a.example.com', NULL, '[]', 0)",
        "INSERT INTO evidence_environments (name, kind, ui_url, api_url, extra_hosts, production_enabled)
         VALUES ('b', 'dev', 'https://b.example.com', NULL, 'not json', 0)",
        "INSERT INTO evidence_environments (name, kind, ui_url, api_url, extra_hosts, production_enabled)
         VALUES ('c', 'dev', NULL, NULL, '[]', 0)",
        "INSERT INTO evidence_environments (name, kind, ui_url, api_url, extra_hosts, production_enabled)
         VALUES ('d', 'dev', 'https://d.example.com', NULL, '[]', 1)",
    ];
    for sql in corrupt {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        Connection::open(database(&dir)).unwrap().execute(sql, []).unwrap();
        assert!(matches!(store.list(), Err(EvidenceError::Storage(_))), "{sql}");
    }
}

#[test]
fn a_newer_schema_version_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    drop(open(&dir));
    Connection::open(database(&dir))
        .unwrap()
        .execute("INSERT INTO evidence_schema_version (version) VALUES (99)", [])
        .unwrap();
    assert!(matches!(SqliteEnvironmentStore::open(database(&dir)), Err(EvidenceError::Storage(_))));
}
