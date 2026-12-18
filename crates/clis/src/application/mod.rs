pub mod manager;
pub mod ports;

pub use manager::CliManager;
pub use ports::{
    ActivityProbe, ArtifactDownloader, AuthProbe, BoxFuture, CancelSignal, CliConfigProvider, CliPathProvider,
    CliStore, DownloadOutcome, InstalledVersion, ManifestFetcher, PinnedCli, ProgressSink, SmokeChecker,
};
