use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Png,
    Webm,
    Zip,
    Json,
}

impl FileKind {
    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "webm" => Some(Self::Webm),
            "zip" => Some(Self::Zip),
            "json" => Some(Self::Json),
            _ => None,
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Webm => "video/webm",
            Self::Zip => "application/zip",
            Self::Json => "application/json",
        }
    }

    pub fn is_attachment(self) -> bool {
        matches!(self, Self::Zip | Self::Json)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileName {
    name: String,
    kind: FileKind,
}

impl FileName {
    pub fn parse(raw: &str) -> Option<Self> {
        let plain =
            !raw.starts_with('.') && raw.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        let (_, extension) = raw.rsplit_once('.')?;
        let kind = FileKind::from_extension(extension)?;
        (plain && !raw.is_empty()).then(|| Self { name: raw.to_string(), kind })
    }

    pub fn as_str(&self) -> &str {
        &self.name
    }

    pub fn kind(&self) -> FileKind {
        self.kind
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvidenceFile {
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_allowlisted_extensions_are_served() {
        assert_eq!(FileKind::from_extension("PNG"), Some(FileKind::Png));
        assert_eq!(FileKind::from_extension("webm"), Some(FileKind::Webm));
        assert_eq!(FileKind::from_extension("html"), None);
        assert_eq!(FileKind::Zip.content_type(), "application/zip");
        assert!(FileKind::Json.is_attachment());
        assert!(!FileKind::Webm.is_attachment());
    }

    #[test]
    fn file_names_must_be_one_plain_component_with_an_allowed_type() {
        for good in ["01-open.png", "video.webm", "trace.zip", "02-api_check.json", "a.b.png"] {
            assert_eq!(FileName::parse(good).map(|name| name.as_str().to_string()), Some(good.to_string()), "{good}");
        }
        for bad in ["", ".png", "../x.png", "a/b.png", "a\\b.png", "a b.png", "x.exe", "noext", "x.", "x\"y.png"] {
            assert!(FileName::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(FileName::parse("trace.zip").map(|name| name.kind()), Some(FileKind::Zip));
    }
}
