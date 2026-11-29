//! Settings, read from the same environment variables Kea.Web used.
//!
//! Both forms work, as before: the canonical `Kea__AccessToken` and the short
//! `KEA_ACCESSTOKEN`. Names are matched ignoring case, and the short form wins.

use std::collections::HashMap;
use std::net::SocketAddr;

use kea_core::netpath;

#[derive(Debug, Clone, PartialEq)]
pub struct KeaOptions {
    pub library_path: String,
    pub access_token: String,
    pub allow_anonymous: bool,
    pub max_concurrent_jobs: usize,
    pub max_queued_jobs: usize,
    pub max_urls_per_job: usize,
    pub max_parallel_downloads: usize,
    pub job_history_limit: usize,
    pub max_stitched_height: u32,
}

impl Default for KeaOptions {
    fn default() -> Self {
        KeaOptions {
            library_path: "library".into(),
            access_token: String::new(),
            allow_anonymous: false,
            max_concurrent_jobs: 1,
            max_queued_jobs: 50,
            max_urls_per_job: 25,
            max_parallel_downloads: 3,
            job_history_limit: 100,
            max_stitched_height: 30_000,
        }
    }
}

const SETTINGS: [&str; 9] = [
    "librarypath",
    "accesstoken",
    "allowanonymous",
    "maxconcurrentjobs",
    "maxqueuedjobs",
    "maxurlsperjob",
    "maxparalleldownloads",
    "jobhistorylimit",
    "maxstitchedheight",
];

/// Picks the `Kea` settings out of an environment, lower-cased name to value.
pub fn map_environment<I: IntoIterator<Item = (String, String)>>(vars: I) -> HashMap<String, String> {
    let mut canonical = HashMap::new();
    let mut short = HashMap::new();
    for (key, value) in vars {
        let k = key.to_lowercase();
        // .NET reads every variable, and also ASPNETCORE_ / DOTNET_ prefixed ones.
        let stripped = k
            .strip_prefix("aspnetcore_")
            .or_else(|| k.strip_prefix("dotnet_"))
            .unwrap_or(&k);
        if let Some(name) = stripped.strip_prefix("kea__") {
            if SETTINGS.contains(&name) {
                canonical.insert(name.to_string(), value.clone());
            }
        }
        if let Some(name) = k.strip_prefix("kea_") {
            if !name.contains("__") && SETTINGS.contains(&name) {
                short.insert(name.to_string(), value);
            }
        }
    }
    canonical.extend(short);
    canonical
}

/// `bool.Parse`: "true" or "false", any case, surrounding spaces allowed.
fn parse_bool(name: &str, v: &str) -> Result<bool, String> {
    match v.trim().to_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!(
            "Failed to convert configuration value '{v}' at 'Kea:{name}' to type 'System.Boolean'."
        )),
    }
}

fn parse_int(name: &str, v: &str) -> Result<i64, String> {
    v.trim()
        .parse::<i32>()
        .map(i64::from)
        .map_err(|_| format!("Failed to convert configuration value '{v}' at 'Kea:{name}' to type 'System.Int32'."))
}

impl KeaOptions {
    /// Builds the options from a mapped environment and checks them, like `KeaOptions.Validate`.
    pub fn from_map(map: &HashMap<String, String>) -> Result<Self, String> {
        let mut o = KeaOptions::default();
        let int = |name: &str, current: i64| -> Result<i64, String> {
            match map.get(&name.to_lowercase()) {
                Some(v) => parse_int(name, v),
                None => Ok(current),
            }
        };
        if let Some(v) = map.get("librarypath") {
            o.library_path = v.clone();
        }
        if let Some(v) = map.get("accesstoken") {
            o.access_token = v.clone();
        }
        if let Some(v) = map.get("allowanonymous") {
            o.allow_anonymous = parse_bool("AllowAnonymous", v)?;
        }
        let concurrent = int("MaxConcurrentJobs", o.max_concurrent_jobs as i64)?;
        let queued = int("MaxQueuedJobs", o.max_queued_jobs as i64)?;
        let urls = int("MaxUrlsPerJob", o.max_urls_per_job as i64)?;
        let parallel = int("MaxParallelDownloads", o.max_parallel_downloads as i64)?;
        let history = int("JobHistoryLimit", o.job_history_limit as i64)?;
        let stitched = int("MaxStitchedHeight", o.max_stitched_height as i64)?;

        if o.library_path.trim().is_empty() {
            return Err("Kea:LibraryPath must be set.".into());
        }
        o.library_path = netpath::full_path(&o.library_path);
        o.max_concurrent_jobs = concurrent.clamp(1, 8) as usize;
        o.max_queued_jobs = queued.clamp(1, 1000) as usize;
        o.max_urls_per_job = urls.clamp(1, 200) as usize;
        o.max_parallel_downloads = parallel.clamp(1, 16) as usize;
        o.job_history_limit = history.clamp(10, 10_000) as usize;
        o.max_stitched_height = stitched.clamp(1_000, 200_000) as u32;
        Ok(o)
    }

    pub fn from_env() -> Result<Self, String> {
        Self::from_map(&map_environment(std::env::vars()))
    }
}

/// Where to listen: `ASPNETCORE_URLS` / `URLS`, then `ASPNETCORE_HTTP_PORTS`, then
/// Kestrel's own default of localhost:5000.
pub fn listen_addresses() -> Result<Vec<SocketAddr>, String> {
    let get = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    if let Some(urls) = get("ASPNETCORE_URLS")
        .or_else(|| get("URLS"))
        .or_else(|| get("DOTNET_URLS"))
    {
        let mut out = Vec::new();
        for u in urls.split(';').map(str::trim).filter(|u| !u.is_empty()) {
            out.extend(parse_url(u)?);
        }
        return Ok(out);
    }
    if let Some(ports) = get("ASPNETCORE_HTTP_PORTS").or_else(|| get("HTTP_PORTS")) {
        let mut out = Vec::new();
        for p in ports.split(';').map(str::trim).filter(|p| !p.is_empty()) {
            let port: u16 = p.parse().map_err(|_| format!("'{p}' is not a port number."))?;
            out.push(SocketAddr::from(([0, 0, 0, 0], port)));
        }
        return Ok(out);
    }
    parse_url("http://localhost:5000")
}

fn parse_url(u: &str) -> Result<Vec<SocketAddr>, String> {
    let rest = u
        .strip_prefix("http://")
        .ok_or_else(|| format!("Only http:// addresses are supported, not '{u}'."))?;
    let hostport = rest.split('/').next().unwrap_or("");
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => {
            (h, p.parse::<u16>().map_err(|_| format!("Bad port in '{u}'."))?)
        }
        _ => (hostport, 80),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    Ok(match host {
        "+" | "*" | "0.0.0.0" | "" => vec![SocketAddr::from(([0, 0, 0, 0], port))],
        "localhost" => vec![SocketAddr::from(([127, 0, 0, 1], port))],
        h => vec![SocketAddr::new(
            h.parse().map_err(|_| format!("Cannot listen on '{h}'."))?,
            port,
        )],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(vars: &[(&str, &str)]) -> HashMap<String, String> {
        map_environment(vars.iter().map(|(k, v)| (k.to_string(), v.to_string())))
    }

    // Port of tests/Kea.Web.Tests/KeaEnvironmentTests.cs.
    #[test]
    fn binds_the_access_token_and_library_path() {
        assert_eq!(map(&[("KEA_ACCESSTOKEN", "s3cret")])["accesstoken"], "s3cret");
        assert_eq!(map(&[("KEA_LIBRARYPATH", "/library")])["librarypath"], "/library");
    }

    #[test]
    fn binds_every_documented_setting_ignoring_case() {
        for v in [
            "KEA_MAXCONCURRENTJOBS",
            "KEA_MAXPARALLELDOWNLOADS",
            "KEA_ALLOWANONYMOUS",
            "KEA_JOBHISTORYLIMIT",
        ] {
            assert_eq!(map(&[(v, "7")]).len(), 1, "{v}");
        }
        assert_eq!(map(&[("kea_accesstoken", "x")])["accesstoken"], "x");
        assert_eq!(map(&[("KEA_AccessToken", "x")])["accesstoken"], "x");
    }

    #[test]
    fn ignores_variables_that_are_not_settings() {
        for v in [
            "KEA_ACCESS_TOKEN",
            "KEA_NOT_A_SETTING",
            "PATH",
            "ASPNETCORE_URLS",
            "KEA_Kea__AccessToken",
        ] {
            assert!(map(&[(v, "x")]).is_empty(), "{v}");
        }
    }

    #[test]
    fn the_canonical_form_works_and_the_short_form_wins() {
        assert_eq!(map(&[("Kea__AccessToken", "a")])["accesstoken"], "a");
        assert_eq!(
            map(&[("Kea__AccessToken", "a"), ("KEA_ACCESSTOKEN", "b")])["accesstoken"],
            "b"
        );
    }

    #[test]
    fn options_are_clamped_and_the_path_made_absolute() {
        let o = KeaOptions::from_map(&map(&[
            ("KEA_MAXCONCURRENTJOBS", "40"),
            ("KEA_LIBRARYPATH", "/tmp/lib"),
        ]))
        .unwrap();
        assert_eq!(o.max_concurrent_jobs, 8);
        assert_eq!(o.library_path, "/tmp/lib");
        assert!(KeaOptions::from_map(&map(&[("KEA_ALLOWANONYMOUS", "1")])).is_err());
        assert!(
            KeaOptions::from_map(&map(&[("KEA_ALLOWANONYMOUS", "True")]))
                .unwrap()
                .allow_anonymous
        );
    }
}
