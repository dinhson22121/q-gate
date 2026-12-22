use std::sync::LazyLock;

const THEME_CSS: &str = include_str!("assets/theme.css");
const THEME_JS: &str = include_str!("assets/theme.js");

pub const HEAD_SLOT: &str = "<!--qgate:head-->";
pub const SIDEBAR_SLOT: &str = "<!--qgate:sidebar-->";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Dashboard,
    Repositories,
    Evidence,
    Settings,
    ReviewRules,
    RedTeam,
}

struct Link {
    nav: Nav,
    href: &'static str,
    label: &'static str,
    icon: &'static str,
}

const LINKS: [Link; 6] = [
    Link {
        nav: Nav::Dashboard,
        href: "/",
        label: "Dashboard",
        icon: r#"<path d="M3 11l9-7 9 7"/><path d="M5 10v10h5v-6h4v6h5V10"/>"#,
    },
    Link {
        nav: Nav::Repositories,
        href: "/repos",
        label: "Repositories",
        icon: r#"<path d="M3 7h6l2 2h10v10H3z"/><path d="M3 11h18"/>"#,
    },
    Link {
        nav: Nav::Evidence,
        href: "/evidence",
        label: "Evidence",
        icon: r#"<rect x="3" y="5" width="14" height="14" rx="2"/><path d="M17 10l4-2v8l-4-2z"/>"#,
    },
    Link {
        nav: Nav::Settings,
        href: "/settings",
        label: "Settings",
        icon: r#"<circle cx="12" cy="12" r="3"/><path d="M12 2.5v3M12 18.5v3M2.5 12h3M18.5 12h3M5.3 5.3l2.1 2.1M16.6 16.6l2.1 2.1M5.3 18.7l2.1-2.1M16.6 7.4l2.1-2.1"/>"#,
    },
    Link {
        nav: Nav::ReviewRules,
        href: "/rules",
        label: "Review rules",
        icon: r#"<path d="M4 6l1.5 1.5L8 5M4 12l1.5 1.5L8 11M4 18l1.5 1.5L8 17"/><path d="M11 6h9M11 12h9M11 18h9"/>"#,
    },
    Link {
        nav: Nav::RedTeam,
        href: "/redteam",
        label: "Red team",
        icon: r#"<path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z"/><path d="M12 8l1.2 2.5 2.8.4-2 2 .5 2.8-2.5-1.3-2.5 1.3.5-2.8-2-2 2.8-.4z"/>"#,
    },
];

const THEME_ICON: &str = r#"<circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4 12H2M22 12h-2M5.6 5.6l1.4 1.4M17 17l1.4 1.4M18.4 5.6L17 7M7 17l-1.4 1.4"/>"#;

static HEAD: LazyLock<String> =
    LazyLock::new(|| format!("<style>\n{THEME_CSS}</style>\n<script>\n{THEME_JS}</script>"));

pub fn render(html: &str, active: Nav) -> String {
    html.replacen(HEAD_SLOT, &HEAD, 1).replacen(SIDEBAR_SLOT, &sidebar(active), 1)
}

fn sidebar(active: Nav) -> String {
    let links: String = LINKS.iter().map(|link| nav_link(link, link.nav == active)).collect();
    format!(
        concat!(
            r#"<aside class="sidebar">"#,
            r#"<a class="brand" href="/"><span class="logo" aria-hidden="true"></span>QGate</a>"#,
            r#"<nav class="nav" aria-label="Main">{links}</nav>"#,
            r#"<button type="button" class="theme-toggle" id="qg-theme" aria-label="Switch theme">{icon}<span class="tt-label">System</span></button>"#,
            "</aside>"
        ),
        links = links,
        icon = svg(THEME_ICON),
    )
}

fn nav_link(link: &Link, current: bool) -> String {
    let marker = if current { r#" aria-current="page""# } else { "" };
    format!(r#"<a class="nav-link" href="{}"{marker}>{}{}</a>"#, link.href, svg(link.icon), link.label)
}

fn svg(paths: &str) -> String {
    format!(
        r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{paths}</svg>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str =
        "<head><!--qgate:head--><style>.x{}</style></head><body><!--qgate:sidebar--><main></main></body>";

    #[test]
    fn fills_both_slots_with_the_shared_theme_and_sidebar() {
        let html = render(PAGE, Nav::ReviewRules);
        assert!(!html.contains(HEAD_SLOT) && !html.contains(SIDEBAR_SLOT));
        assert!(
            html.find("--color-background").unwrap() < html.find(".x{}").unwrap(),
            "page styles override the theme"
        );
        assert!(html.contains(r#"id="qg-theme""#) && html.contains("qgate-theme"));
        assert_eq!(LINKS.iter().filter(|link| html.contains(&format!(r#"href="{}""#, link.href))).count(), LINKS.len());
    }

    #[test]
    fn marks_only_the_active_page_as_current() {
        for link in &LINKS {
            let html = render(PAGE, link.nav);
            assert_eq!(html.matches(r#" aria-current="page">"#).count(), 1);
            assert!(html.contains(&format!(r#"href="{}" aria-current="page">"#, link.href)));
        }
    }

    #[test]
    fn shared_assets_respect_the_dashboard_asset_rules() {
        let html = render(PAGE, Nav::Dashboard);
        for forbidden in [
            "://",
            "@import",
            "<link",
            "src=",
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "eval(",
            "new Function",
            "setTimeout(\"",
            "javascript:",
        ] {
            assert!(!html.contains(forbidden), "{forbidden}");
        }
    }

    #[test]
    fn leaves_pages_without_slots_unchanged() {
        assert_eq!(render("<p>plain</p>", Nav::Settings), "<p>plain</p>");
    }

    #[test]
    fn both_dark_blocks_define_identical_custom_properties() {
        use std::collections::BTreeMap;

        fn extract_props(selector: &str) -> BTreeMap<String, String> {
            let start = THEME_CSS.find(selector).unwrap_or_else(|| panic!("missing {selector}"));
            let after = &THEME_CSS[start + selector.len()..];
            let open = after.find('{').unwrap();
            let body = &after[open + 1..];
            let close = body.find('}').unwrap();
            let mut props = BTreeMap::new();
            for decl in body[..close].split(';') {
                let Some((name, val)) = decl.split_once(':') else { continue };
                let name = name.trim();
                if name.starts_with("--") {
                    props.insert(name.to_string(), val.trim().to_string());
                }
            }
            props
        }

        let explicit = extract_props(r#":root[data-theme="dark"]"#);
        let media = extract_props(":root:not([data-theme])");
        assert!(!explicit.is_empty());
        assert_eq!(explicit, media, "dark theme blocks must define identical custom properties and values");
        for token in [
            "--rule-global-bg",
            "--rule-global-fg",
            "--rule-learned-bg",
            "--rule-learned-fg",
            "--rule-team-bg",
            "--rule-team-fg",
            "--rule-off-fg",
            "--score-good-fg",
            "--score-warn-fg",
        ] {
            assert!(explicit.contains_key(token), "missing dark token {token}");
        }
    }
}
