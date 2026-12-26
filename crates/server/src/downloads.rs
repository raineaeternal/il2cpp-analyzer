//! Downloads symbol files. There are two sources:
//!
//! - qpackages.com: every hour, all versions that are not here yet.
//! - mods.bsquest.xyz: a list every hour, and a file when a crash needs it.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::files::SymbolFiles;

pub struct Sources {
    pub qpackages: Url,
    pub so_info: Url,
}

impl Default for Sources {
    fn default() -> Self {
        let url = |text| Url::parse(text).expect("valid URL");
        Self {
            qpackages: url("https://qpackages.com/"),
            so_info: url("https://mods.bsquest.xyz/so-info.json"),
        }
    }
}

pub struct Downloads {
    files: Arc<SymbolFiles>,
    sources: Sources,
    client: Client,
    /// Where to download libraries from mods.bsquest.xyz, by build ID.
    so_info: Mutex<HashMap<String, String>>,
}

#[derive(Deserialize)]
struct SoInfo {
    #[serde(default)]
    stripped: bool,
    #[serde(default)]
    debug: bool,
}

#[derive(Deserialize)]
struct PackageVersion {
    version: String,
}

#[derive(Deserialize)]
struct Package {
    config: PackageConfig,
}

#[derive(Deserialize)]
struct PackageConfig {
    info: PackageInfo,
}

#[derive(Deserialize)]
struct PackageInfo {
    #[serde(rename = "additionalData")]
    additional_data: AdditionalData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdditionalData {
    debug_so_link: Option<String>,
    static_linking: Option<bool>,
}

impl Downloads {
    pub fn new(files: Arc<SymbolFiles>, sources: Sources) -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            // Between two parts of a file, so a large one can take longer.
            .read_timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            files,
            sources,
            client,
            so_info: Mutex::default(),
        })
    }

    /// Gets the list of libraries at mods.bsquest.xyz.
    pub async fn update_so_info(&self) -> Result<()> {
        let list: HashMap<String, HashMap<String, SoInfo>> =
            self.json(self.sources.so_info.clone()).await?;
        let mut available = HashMap::new();
        for (build_id, links) in list {
            for (link, so) in links {
                if so.debug && !so.stripped {
                    available.insert(build_id.to_ascii_lowercase(), link);
                }
            }
        }
        *self.so_info() = available;
        Ok(())
    }

    /// Downloads the libraries with these build IDs, if mods.bsquest.xyz has them.
    pub async fn get_missing(&self, build_ids: &[String]) {
        for build_id in build_ids {
            let build_id = build_id.to_ascii_lowercase();
            if self.files.symbols().contains(&build_id) {
                continue;
            }
            let Some(link) = self.so_info().get(&build_id).cloned() else {
                continue;
            };
            let path = format!("bsquest/{build_id}.so");
            match self.download(&link, path.as_ref()).await {
                Ok(true) => {}
                Ok(false) => eprintln!("{link} does not exist"),
                Err(e) => eprintln!("{e:#}"),
            }
            // Not again before the next update, even if it failed.
            self.so_info().remove(&build_id);
        }
    }

    /// Downloads the new versions of all packages at qpackages.com.
    pub async fn update_qpackages(&self) -> Result<()> {
        let packages: Vec<String> = self.json(self.sources.qpackages.clone()).await?;
        for package in packages {
            if let Err(e) = self.update_package(&package).await {
                eprintln!("{e:#}");
            }
        }
        Ok(())
    }

    async fn update_package(&self, package: &str) -> Result<()> {
        let mut url = self.package_url(&[package])?;
        url.set_query(Some("limit=0"));
        for PackageVersion { version } in self.json::<Vec<_>>(url).await? {
            if let Err(e) = self.update_version(package, &version).await {
                eprintln!("{e:#}");
            }
        }
        Ok(())
    }

    async fn update_version(&self, package: &str, version: &str) -> Result<()> {
        let path = &package_path(package, version)?;
        if self.files.exists(path) {
            return Ok(());
        }
        let details: Package = self.json(self.package_url(&[package, version])?).await?;
        let data = details.config.info.additional_data;
        let link = data
            .debug_so_link
            .filter(|link| !link.is_empty() && data.static_linking != Some(true));
        let found = match link {
            Some(link) => self.download(&link, path).await?,
            None => false,
        };
        if !found {
            // The empty file says that there is nothing to download. After a
            // network error there is no file, so the next update tries again.
            self.store(self.files.temporary()?, path).await?;
        }
        Ok(())
    }

    fn package_url(&self, parts: &[&str]) -> Result<Url> {
        let mut url = self.sources.qpackages.clone();
        url.path_segments_mut()
            .ok()
            .context("Invalid URL for qpackages")?
            .pop_if_empty()
            .extend(parts);
        Ok(url)
    }

    /// Returns `false` if the file does not exist there.
    async fn download(&self, link: &str, path: &Path) -> Result<bool> {
        let failed = || format!("Cannot download {link}");
        let response = self.client.get(link).send().await.with_context(failed)?;
        if matches!(response.status(), StatusCode::NOT_FOUND | StatusCode::GONE) {
            return Ok(false);
        }
        let mut response = response.error_for_status().with_context(failed)?;
        let mut file = self.files.temporary()?;
        while let Some(part) = response.chunk().await.with_context(failed)? {
            file.write_all(&part).with_context(failed)?;
        }
        self.store(file, path).await?;
        println!("Downloaded {}", path.display());
        Ok(true)
    }

    async fn store(&self, file: tempfile::NamedTempFile, path: &Path) -> Result<()> {
        let (files, path) = (self.files.clone(), path.to_owned());
        tokio::task::spawn_blocking(move || files.store(file, &path)).await?
    }

    async fn json<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        let failed = || format!("Cannot read {url}");
        let response = self.client.get(url.clone()).send().await;
        let response = response.and_then(|r| r.error_for_status());
        response
            .with_context(failed)?
            .json()
            .await
            .with_context(failed)
    }

    fn so_info(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.so_info.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The names come from another server, so they must not leave the directory.
fn package_path(package: &str, version: &str) -> Result<PathBuf> {
    for name in [package, version] {
        ensure!(
            !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\', '\0']),
            "Invalid package name {package:?} {version:?}"
        );
    }
    Ok(Path::new("qpackages")
        .join(package)
        .join(format!("{version}.so")))
}
