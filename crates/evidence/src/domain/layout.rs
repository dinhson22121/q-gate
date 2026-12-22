use chrono::{DateTime, Utc};

use super::run::TicketKey;

const MAX_SEGMENT_CHARS: usize = 60;
const FOLDER_TIME_FORMAT: &str = "%Y-%m-%d_%H%M";
const WINDOWS_RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2",
    "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn safe_segment(raw: &str) -> String {
    let mapped: String = raw
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .take(MAX_SEGMENT_CHARS)
        .collect();
    let trimmed = mapped.trim_start_matches('.').trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return "_".to_string();
    }
    let stem = trimmed.split('.').next().unwrap_or_default();
    if WINDOWS_RESERVED.iter().any(|reserved| reserved.eq_ignore_ascii_case(stem)) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

pub fn run_folder(ticket: &TicketKey, started_at: DateTime<Utc>, environment: &str) -> String {
    format!("{}/{}_{}", safe_segment(ticket.as_str()), started_at.format(FOLDER_TIME_FORMAT), safe_segment(environment))
}

pub fn numbered(folder: &str, attempt: u32) -> String {
    if attempt <= 1 { folder.to_string() } else { format!("{folder}_{attempt}") }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn segments_keep_safe_characters_and_replace_the_rest() {
        assert_eq!(safe_segment("Staging EU"), "Staging_EU");
        assert_eq!(safe_segment(r#"a<b>c:d"e/f\g|h?i*j"#), "a_b_c_d_e_f_g_h_i_j");
        assert_eq!(safe_segment("môi trường"), "m_i_tr__ng");
        assert_eq!(safe_segment("../../etc"), "_.._etc");
        assert_eq!(safe_segment("dev. "), "dev");
        assert_eq!(safe_segment("..."), "_");
        assert_eq!(safe_segment(""), "_");
        assert_eq!(safe_segment(&"x".repeat(80)).len(), MAX_SEGMENT_CHARS);
    }

    #[test]
    fn windows_reserved_names_get_a_prefix() {
        assert_eq!(safe_segment("con"), "_con");
        assert_eq!(safe_segment("LPT1.txt"), "_LPT1.txt");
        assert_eq!(safe_segment("CON-1"), "CON-1");
        assert_eq!(safe_segment("console"), "console");
    }

    #[test]
    fn run_folders_group_by_ticket_then_time_and_environment() {
        let key = TicketKey::parse("SHOP-12").unwrap();
        let at = Utc.with_ymd_and_hms(2026, 12, 22, 9, 5, 59).unwrap();
        let folder = run_folder(&key, at, "Staging EU");
        assert_eq!(folder, "SHOP-12/2026-12-22_0905_Staging_EU");
        assert_eq!(numbered(&folder, 1), folder);
        assert_eq!(numbered(&folder, 3), "SHOP-12/2026-12-22_0905_Staging_EU_3");
    }
}
