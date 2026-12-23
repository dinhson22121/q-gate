use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Go,
    Java,
    JavaScript,
    TypeScript,
    Python,
    Rust,
    Other,
}

impl Language {
    pub fn from_path(path: &str) -> Self {
        let extension = path.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()).unwrap_or_default();
        match extension.as_str() {
            "go" => Self::Go,
            "java" => Self::Java,
            "js" | "jsx" | "mjs" | "cjs" => Self::JavaScript,
            "ts" | "tsx" | "mts" | "cts" => Self::TypeScript,
            "py" | "pyi" => Self::Python,
            "rs" => Self::Rust,
            _ => Self::Other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Go => "go",
            Self::Java => "java",
            Self::JavaScript => "javascript",
            Self::TypeScript => "typescript",
            Self::Python => "python",
            Self::Rust => "rust",
            Self::Other => "other",
        }
    }
}

const SOURCE_EXTENSIONS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "ps1",
    "bat",
    "kt",
    "kts",
    "scala",
    "groovy",
    "gradle",
    "c",
    "h",
    "cc",
    "cpp",
    "hpp",
    "cs",
    "php",
    "rb",
    "swift",
    "m",
    "mm",
    "dart",
    "lua",
    "pl",
    "sql",
    "vue",
    "svelte",
    "html",
    "css",
    "scss",
    "yml",
    "yaml",
    "toml",
    "tf",
    "tfvars",
    "hcl",
    "json",
    "xml",
    "cmd",
    "cmake",
    "nix",
    "zig",
    "dockerfile",
];

const SOURCE_FILE_NAMES: &[&str] = &["dockerfile", "makefile", "jenkinsfile", "gemfile", "rakefile", "cmakelists.txt"];

const DOCKERFILE_PREFIX: &str = "dockerfile.";

pub fn is_source_path(path: &str) -> bool {
    if Language::from_path(path) != Language::Other {
        return true;
    }
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    SOURCE_FILE_NAMES.contains(&name.as_str())
        || name.starts_with(DOCKERFILE_PREFIX)
        || name.rsplit_once('.').is_some_and(|(_, extension)| SOURCE_EXTENSIONS.contains(&extension))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_paths_cover_code_scripts_and_build_files_but_not_assets() {
        for path in [
            "a.js",
            "src/Main.KT",
            "run.sh",
            "q.sql",
            "docker/Dockerfile",
            "Makefile",
            ".github/ci.yml",
            "Dockerfile.dev",
            "package.json",
            "CMakeLists.txt",
        ] {
            assert!(is_source_path(path), "{path}");
        }
        for path in ["logo.png", "font.woff2", "notes.txt", "data.bin", "sh", "dir.sh/blob"] {
            assert!(!is_source_path(path), "{path}");
        }
    }

    #[test]
    fn detects_supported_languages_from_extension() {
        assert_eq!(Language::from_path("cmd/main.go"), Language::Go);
        assert_eq!(Language::from_path("src/App.java"), Language::Java);
        assert_eq!(Language::from_path("web/index.JSX"), Language::JavaScript);
        assert_eq!(Language::from_path("web/app.tsx"), Language::TypeScript);
        assert_eq!(Language::from_path("tools/x.py"), Language::Python);
        assert_eq!(Language::from_path("src/lib.rs"), Language::Rust);
    }

    #[test]
    fn unknown_or_missing_extension_is_other() {
        assert_eq!(Language::from_path("Makefile"), Language::Other);
        assert_eq!(Language::from_path("README.md"), Language::Other);
        assert_eq!(Language::Other.as_str(), "other");
    }
}
