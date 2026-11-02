//! Compatibility and update diagnostics for provider CLIs.
//!
//! This module owns version policy and public release lookups. It never starts a
//! provider CLI: `CommandAdapter` remains the subprocess boundary.

use super::{ProviderId, ProviderStatus};
use reqwest::Client;
use serde::Deserialize;
use std::{cmp::Ordering, collections::BTreeMap, fmt, time::Duration};

const UPDATE_TIMEOUT: Duration = Duration::from_secs(5);

/// A provider CLI release number, parsed independently of each CLI's prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
}

impl Version {
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Finds the first `major.minor[.patch]` sequence in `--version` output.
    pub fn parse(text: &str) -> Option<Self> {
        for word in text.split(|c: char| !c.is_ascii_digit() && c != '.') {
            let word = word.trim_matches('.');
            let mut parts = word.split('.');
            let Some(major) = parts.next().and_then(|part| part.parse().ok()) else {
                continue;
            };
            let Some(minor) = parts.next().and_then(|part| part.parse().ok()) else {
                continue;
            };
            let patch = match parts.next() {
                Some(part) => match part.parse() {
                    Ok(patch) => patch,
                    Err(_) => continue,
                },
                None => 0,
            };
            if parts.next().is_none() {
                return Some(Self::new(major, minor, patch));
            }
        }
        None
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch))
    }
}
impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compatibility {
    NotInstalled,
    UnreadableVersion,
    Unsupported {
        installed: Version,
        minimum: Version,
    },
    Supported {
        installed: Version,
        minimum: Version,
    },
}
impl fmt::Display for Compatibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => f.write_str("not installed"),
            Self::UnreadableVersion => f.write_str("cannot parse the CLI version"),
            Self::Unsupported { installed, minimum } => {
                write!(f, "unsupported ({installed}; requires >= {minimum})")
            }
            Self::Supported { installed, minimum } => {
                write!(f, "supported ({installed}; minimum {minimum})")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    NotChecked,
    Current { version: Version },
    Available { installed: Version, latest: Version },
    CouldNotCheck,
}
impl fmt::Display for UpdateStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotChecked => {
                f.write_str("not checked (CLI is not installed or version is unreadable)")
            }
            Self::Current { version } => write!(f, "current ({version})"),
            Self::Available { installed, latest } => {
                write!(f, "available ({installed} -> {latest})")
            }
            Self::CouldNotCheck => f.write_str("could not check public release registry"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderDoctorResult {
    pub provider: ProviderId,
    pub compatibility: Compatibility,
    pub update: UpdateStatus,
    pub detail: Option<String>,
}
impl ProviderDoctorResult {
    pub fn installed_text(&self) -> &'static str {
        if matches!(self.compatibility, Compatibility::NotInstalled) {
            "no"
        } else {
            "yes"
        }
    }
}

#[derive(Debug, Clone)]
pub struct DoctorReport {
    pub providers: Vec<ProviderDoctorResult>,
}

/// The public release-query boundary, so diagnostics stay testable offline.
#[async_trait::async_trait]
pub trait ReleaseLookup: Send + Sync {
    async fn latest(&self, provider: ProviderId) -> Result<Version, ()>;
}

pub struct Doctor<L = RegistryLookup> {
    lookup: L,
}
impl Doctor<RegistryLookup> {
    pub fn new() -> Self {
        Self {
            lookup: RegistryLookup::new(),
        }
    }
}
impl Default for Doctor<RegistryLookup> {
    fn default() -> Self {
        Self::new()
    }
}
impl<L: ReleaseLookup> Doctor<L> {
    pub fn with_lookup(lookup: L) -> Self {
        Self { lookup }
    }

    pub async fn check(&self, statuses: BTreeMap<ProviderId, ProviderStatus>) -> DoctorReport {
        let (claude, codex, mistral, opencode, cursor) = tokio::join!(
            self.check_provider(ProviderId::Claude, statuses.get(&ProviderId::Claude)),
            self.check_provider(ProviderId::Codex, statuses.get(&ProviderId::Codex)),
            self.check_provider(ProviderId::Mistral, statuses.get(&ProviderId::Mistral)),
            self.check_provider(ProviderId::OpenCode, statuses.get(&ProviderId::OpenCode)),
            self.check_provider(ProviderId::Cursor, statuses.get(&ProviderId::Cursor)),
        );
        DoctorReport {
            providers: vec![claude, codex, mistral, opencode, cursor],
        }
    }

    async fn check_provider(
        &self,
        provider: ProviderId,
        status: Option<&ProviderStatus>,
    ) -> ProviderDoctorResult {
        let Some(status) = status.filter(|status| status.installed) else {
            return result(
                provider,
                Compatibility::NotInstalled,
                UpdateStatus::NotChecked,
                None,
            );
        };
        let Some(installed) = status.version.as_deref().and_then(Version::parse) else {
            return result(
                provider,
                Compatibility::UnreadableVersion,
                UpdateStatus::NotChecked,
                status.last_error.clone(),
            );
        };
        let minimum = minimum_version(provider);
        let compatibility = if installed < minimum {
            Compatibility::Unsupported { installed, minimum }
        } else {
            Compatibility::Supported { installed, minimum }
        };
        let update = match self.lookup.latest(provider).await {
            Ok(latest) if latest > installed => UpdateStatus::Available { installed, latest },
            Ok(_) => UpdateStatus::Current { version: installed },
            Err(()) => UpdateStatus::CouldNotCheck,
        };
        result(provider, compatibility, update, status.last_error.clone())
    }
}

fn result(
    provider: ProviderId,
    compatibility: Compatibility,
    update: UpdateStatus,
    detail: Option<String>,
) -> ProviderDoctorResult {
    ProviderDoctorResult {
        provider,
        compatibility,
        update,
        detail,
    }
}

/// Minimum releases that support Ducky's non-interactive stream invocation.
pub(crate) fn minimum_version(provider: ProviderId) -> Version {
    match provider {
        ProviderId::Claude => Version::new(1, 0, 0),
        ProviderId::Codex => Version::new(0, 1, 0),
        ProviderId::Mistral => Version::new(0, 1, 0),
        ProviderId::OpenCode => Version::new(2, 0, 0),
        ProviderId::Cursor => Version::new(2026, 10, 1),
    }
}

pub(crate) fn version_supported(provider: ProviderId, version: Option<&str>) -> bool {
    version
        .and_then(Version::parse)
        .is_none_or(|installed| installed >= minimum_version(provider))
}

pub struct RegistryLookup {
    client: Client,
}
impl RegistryLookup {
    fn new() -> Self {
        Self {
            client: Client::builder()
                .timeout(UPDATE_TIMEOUT)
                .build()
                .expect("valid HTTP client"),
        }
    }
}
#[derive(Deserialize)]
struct NpmRelease {
    version: String,
}
#[derive(Deserialize)]
struct PypiRelease {
    info: PypiInfo,
}
#[derive(Deserialize)]
struct PypiInfo {
    version: String,
}

#[async_trait::async_trait]
impl ReleaseLookup for RegistryLookup {
    async fn latest(&self, provider: ProviderId) -> Result<Version, ()> {
        let version = match provider {
            ProviderId::Claude => npm(&self.client, "@anthropic-ai%2Fclaude-code").await?,
            ProviderId::Codex => npm(&self.client, "@openai%2Fcodex").await?,
            ProviderId::Mistral => pypi(&self.client).await?,
            ProviderId::OpenCode => npm(&self.client, "@opencode%2Fcli").await?,
            ProviderId::Cursor => cursor(&self.client).await?,
        };
        Version::parse(&version).ok_or(())
    }
}

/// Read the official installer's release URL without executing any script.
/// A changed format remains unknown rather than guessing from today's date.
fn cursor_release(script: &str) -> Option<&str> {
    let url = script
        .lines()
        .find_map(|line| line.trim().strip_prefix("DOWNLOAD_URL="))?;
    let release = url
        .split_once("https://downloads.cursor.com/lab/")?
        .1
        .split('/')
        .next()?;
    Version::parse(release)?;
    Some(release)
}

async fn cursor(client: &Client) -> Result<String, ()> {
    let script = client
        .get("https://cursor.com/install")
        .send()
        .await
        .map_err(|_| ())?
        .error_for_status()
        .map_err(|_| ())?
        .text()
        .await
        .map_err(|_| ())?;
    cursor_release(&script).map(str::to_owned).ok_or(())
}

async fn npm(client: &Client, package: &str) -> Result<String, ()> {
    client
        .get(format!("https://registry.npmjs.org/{package}/latest"))
        .send()
        .await
        .map_err(|_| ())?
        .error_for_status()
        .map_err(|_| ())?
        .json::<NpmRelease>()
        .await
        .map_err(|_| ())
        .map(|release| release.version)
}
async fn pypi(client: &Client) -> Result<String, ()> {
    client
        .get("https://pypi.org/pypi/mistral-vibe/json")
        .send()
        .await
        .map_err(|_| ())?
        .error_for_status()
        .map_err(|_| ())?
        .json::<PypiRelease>()
        .await
        .map_err(|_| ())
        .map(|release| release.info.version)
}

#[cfg(test)]
mod tests {
    use super::super::QuotaKnowledge;
    use super::*;

    struct StaticLookup(Result<Version, ()>);
    #[async_trait::async_trait]
    impl ReleaseLookup for StaticLookup {
        async fn latest(&self, _: ProviderId) -> Result<Version, ()> {
            self.0
        }
    }
    fn status(provider: ProviderId, version: &str) -> ProviderStatus {
        ProviderStatus {
            id: provider,
            enabled: true,
            installed: true,
            version: Some(version.into()),
            quota: QuotaKnowledge::Unknown,
            cooldown_until: None,
            last_error: None,
        }
    }

    #[test]
    fn parses_versions_embedded_in_cli_output() {
        assert_eq!(
            Version::parse("codex-cli 0.45.2 (abc)"),
            Some(Version::new(0, 45, 2))
        );
        assert_eq!(Version::parse("v2.4"), Some(Version::new(2, 4, 0)));
        assert_eq!(Version::parse("version unknown"), None);
    }

    #[tokio::test]
    async fn doctor_includes_opencode_and_checks_the_verified_major_version() {
        let doctor = Doctor::with_lookup(StaticLookup(Ok(Version::new(2, 0, 26))));
        let report = doctor
            .check(BTreeMap::from([(
                ProviderId::OpenCode,
                status(ProviderId::OpenCode, "opencode v2.0.26"),
            )]))
            .await;
        assert_eq!(report.providers.len(), ProviderId::ALL.len());
        let opencode = report
            .providers
            .iter()
            .find(|item| item.provider == ProviderId::OpenCode)
            .unwrap();
        assert!(matches!(
            opencode.compatibility,
            Compatibility::Supported { .. }
        ));
        let old = doctor
            .check_provider(
                ProviderId::OpenCode,
                Some(&status(ProviderId::OpenCode, "1.3.13")),
            )
            .await;
        assert!(matches!(
            old.compatibility,
            Compatibility::Unsupported { .. }
        ));
    }

    #[test]
    fn cursor_update_lookup_only_reads_the_official_release_url() {
        let script = "#!/bin/sh\nDOWNLOAD_URL=\"https://downloads.cursor.com/lab/2026.10.01-e373342/${OS}/${ARCH}/agent-cli-package.tar.gz\"\necho never execute this";
        assert_eq!(cursor_release(script), Some("2026.10.01-e373342"));
        assert!(
            cursor_release("DOWNLOAD_URL=https://example.com/lab/2026.10.01/package").is_none()
        );
        assert!(
            cursor_release("DOWNLOAD_URL=https://downloads.cursor.com/lab/latest/package")
                .is_none()
        );
        assert!(cursor_release("unknown new installer format").is_none());
    }

    #[tokio::test]
    async fn cursor_date_versions_are_checked_without_inventing_updates() {
        let version = Version::new(2026, 10, 1);
        assert_eq!(Version::parse("2026.10.01-e373342"), Some(version));
        let doctor = Doctor::with_lookup(StaticLookup(Err(())));
        let item = doctor
            .check_provider(
                ProviderId::Cursor,
                Some(&status(ProviderId::Cursor, "2026.10.01-e373342")),
            )
            .await;
        assert!(matches!(
            item.compatibility,
            Compatibility::Supported { .. }
        ));
        assert_eq!(item.update, UpdateStatus::CouldNotCheck);
    }

    /// The two things `check_provider` is for: a CLI too old to drive, and a
    /// newer one worth having.
    #[tokio::test]
    async fn identifies_an_unsupported_cli_and_an_update() {
        // Claude's floor is 1.0.0, so 0.11.0 is below it — and 0.13.0 is on
        // offer, which is newer than what is installed but still not enough.
        let doctor = Doctor::with_lookup(StaticLookup(Ok(Version::new(0, 13, 0))));
        let item = doctor
            .check_provider(
                ProviderId::Claude,
                Some(&status(ProviderId::Claude, "0.11.0")),
            )
            .await;

        assert!(matches!(
            item.compatibility,
            Compatibility::Unsupported { .. }
        ));
        assert!(matches!(item.update, UpdateStatus::Available { .. }));
    }

    /// A CLI that clears the floor is supported, and one that is already the
    /// latest is not nagged about.
    #[tokio::test]
    async fn a_current_supported_cli_is_reported_as_nothing_to_do() {
        let doctor = Doctor::with_lookup(StaticLookup(Ok(Version::new(1, 2, 0))));
        let item = doctor
            .check_provider(
                ProviderId::Claude,
                Some(&status(ProviderId::Claude, "1.2.0")),
            )
            .await;

        assert!(matches!(
            item.compatibility,
            Compatibility::Supported { .. }
        ));
        assert!(matches!(item.update, UpdateStatus::Current { .. }));
    }

    /// A provider that will not say what it is cannot be judged, and saying so
    /// is different from saying it is broken.
    #[tokio::test]
    async fn a_cli_whose_version_cannot_be_read_is_not_called_unsupported() {
        let doctor = Doctor::with_lookup(StaticLookup(Err(())));
        let mut unreadable = status(ProviderId::Codex, "1.0.0");
        unreadable.version = Some("who knows".into());
        let item = doctor
            .check_provider(ProviderId::Codex, Some(&unreadable))
            .await;

        assert!(matches!(
            item.compatibility,
            Compatibility::UnreadableVersion
        ));
        assert!(matches!(item.update, UpdateStatus::NotChecked));
    }
}
