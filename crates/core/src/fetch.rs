//! Fetch remote MRT files into a local cache before parsing.
//!
//! The parser can read an `http(s)://` URL by itself, but that path has no
//! timeout and no reuse: a stalled connection hangs the query, and a repeated
//! search downloads the same bytes again. This module downloads with a bounded
//! client, stores the file under a content-independent key, and returns a local
//! path for `BgpkitParser`.
//!
//! Layout: `<cache>/<fnv64-of-url>.<suffix>`, where the suffix is kept from the
//! URL so the parser's decompression detection sees the same name it would have
//! seen from the network. Downloads write to `<name>.part` and are renamed, so a
//! crashed download never looks like a cached file.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use duckdb_neo::{Result, error::Error};

/// Cache ceiling. Extension files are a few MB each; a multi-gigabyte cache
/// covers weeks of ad-hoc searching and is pruned oldest-first past this.
const CACHE_LIMIT_BYTES: u64 = 5 * 1024 * 1024 * 1024;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(900);

/// The cache directory: `BGPKIT_DUCKDB_CACHE`, else `$XDG_CACHE_HOME/bgpkit-duckdb`,
/// else `$HOME/.cache/bgpkit-duckdb`. `None` means no cache is possible and the
/// caller should hand the URL to the parser unchanged.
pub fn default_cache_dir() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("BGPKIT_DUCKDB_CACHE") {
        if explicit.is_empty() {
            return None;
        }
        return Some(PathBuf::from(explicit));
    }
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(base.join("bgpkit-duckdb"))
}

/// Resolve a file location for the parser. Local paths and non-HTTP sources are
/// returned unchanged; an HTTP(S) URL is downloaded into `cache` when one is
/// given, otherwise downloaded to a temporary file so the timeout still applies.
pub fn resolve(url: &str, cache: Option<&Path>, proxy: Option<&str>) -> Result<String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Ok(url.to_string());
    }
    let effective = match proxy {
        Some(base) => proxied(url, base)?,
        None => url.to_string(),
    };
    let name = file_name(&effective);
    let cached = cache.map(|dir| dir.join(&name));
    if let Some(path) = &cached
        && is_usable(path)
    {
        return Ok(path.to_string_lossy().into_owned());
    }
    let target = match (cache, cached) {
        (Some(dir), Some(path)) => {
            fs::create_dir_all(dir).map_err(|error| {
                Error::internal(format!(
                    "bgpkit: cannot create cache directory {}: {error}",
                    dir.display()
                ))
            })?;
            path
        }
        _ => std::env::temp_dir().join(&name),
    };
    download(&effective, &target)?;
    if let Some(dir) = cache {
        prune(dir, CACHE_LIMIT_BYTES);
    }
    Ok(target.to_string_lossy().into_owned())
}

/// `https://origin/path` through a path-preserving proxy becomes
/// `<base>/origin/path`, which is the scheme the BGPKIT fetch proxy serves.
fn proxied(url: &str, base: &str) -> Result<String> {
    let base = base.trim_end_matches('/');
    if base.is_empty() {
        return Ok(url.to_string());
    }
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(Error::invalid_input(format!(
            "bgpkit: proxy must start with http:// or https://, got {base}"
        )));
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or_else(|| Error::invalid_input(format!("bgpkit: cannot proxy {url}")))?;
    Ok(format!("{base}/{rest}"))
}

fn is_usable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.len() > 0)
        .unwrap_or(false)
}

/// `fnv64(url).<suffix>`; FNV is stable across processes, unlike RandomState.
fn file_name(url: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in url.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}.{}", suffix(url))
}

fn suffix(url: &str) -> &'static str {
    let path = url.split('?').next().unwrap_or(url);
    if path.ends_with(".gz") {
        "gz"
    } else if path.ends_with(".bz2") {
        "bz2"
    } else if path.ends_with(".zst") {
        "zst"
    } else if path.ends_with(".xz") {
        "xz"
    } else {
        "mrt"
    }
}

fn download(url: &str, target: &Path) -> Result<()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(RESPONSE_TIMEOUT))
        .timeout_global(Some(DOWNLOAD_TIMEOUT))
        .user_agent(crate::USER_AGENT)
        .build()
        .into();

    let part = target.with_extension(format!(
        "{}part",
        target
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| format!("{value}."))
            .unwrap_or_default()
    ));

    // One attempt only. A retry doubles the time a stalled connection occupies a
    // worker, and for a multi-megabyte file the second attempt rarely succeeds
    // where the first failed; the error names the URL so a rerun is explicit.
    let result = fetch_once(&agent, url, &part);
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result.map_err(|message| Error::api_error(format!("bgpkit: {url}: {message}")))?;
    fs::rename(&part, target).map_err(|error| {
        Error::internal(format!(
            "bgpkit: cannot move {} into place: {error}",
            target.display()
        ))
    })
}

fn fetch_once(agent: &ureq::Agent, url: &str, part: &Path) -> std::result::Result<(), String> {
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| format!("request failed: {error}"))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    let mut file =
        fs::File::create(part).map_err(|error| format!("cache write failed: {error}"))?;
    io::copy(&mut response.body_mut().as_reader(), &mut file)
        .map_err(|error| format!("transfer failed: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("cache sync failed: {error}"))?;
    let size = file
        .metadata()
        .map_err(|error| format!("cache stat failed: {error}"))?
        .len();
    if size == 0 {
        return Err("downloaded file is empty".to_string());
    }
    Ok(())
}

/// Remove the oldest cached files until the directory fits under `limit`.
fn prune(dir: &Path, limit: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total += meta.len();
        files.push((modified, meta.len(), entry.path()));
    }
    if total <= limit {
        return;
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    for (_, size, path) in files {
        if total <= limit {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}
