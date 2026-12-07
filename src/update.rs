//! Update checker: asks GitHub for the latest release of Flash Health and,
//! if it is newer, downloads its setup .exe and runs it (the setup closes the
//! app and updates it in place).

pub const REPO: &str = "planetpannett/flash-health";

pub fn releases_url() -> String {
    format!("https://github.com/{}/releases", REPO)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// Version without the leading "v", e.g. "1.1.3".
    pub version: String,
    /// The release page on GitHub.
    pub page: String,
    /// Direct download of FlashHealth-Setup-x.y.z.exe, if the release has one.
    pub setup_url: Option<String>,
    pub setup_name: Option<String>,
}

/// "v1.2.10" -> [1, 2, 10]
fn parts(v: &str) -> Vec<u64> {
    v.trim()
        .trim_start_matches(['v', 'V'])
        .split(['.', '-', '+'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

/// True when `latest` is a higher version than `current`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    let (mut a, mut b) = (parts(latest), parts(current));
    a.resize(3, 0);
    b.resize(3, 0);
    a > b
}

/// Parse the "key=value" lines the PowerShell script prints.
fn parse(out: &str) -> Option<Release> {
    let mut version = None;
    let mut page = None;
    let mut setup_url = None;
    let mut setup_name = None;
    for line in out.lines() {
        let Some((k, v)) = line.trim().split_once('=') else { continue };
        let v = v.trim().to_string();
        if v.is_empty() {
            continue;
        }
        match k {
            "tag" => version = Some(v.trim_start_matches(['v', 'V']).to_string()),
            "page" => page = Some(v),
            "asset" => {
                // name|url — first asset whose name ends with Setup-*.exe
                if setup_url.is_none() {
                    if let Some((n, u)) = v.split_once('|') {
                        setup_name = Some(n.to_string());
                        setup_url = Some(u.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    Some(Release {
        version: version?,
        page: page.unwrap_or_else(releases_url),
        setup_url,
        setup_name,
    })
}

/// Ask GitHub for the latest release. `Ok(Some(..))` when it is newer than
/// this build, `Ok(None)` when this build is up to date.
pub fn check() -> Result<Option<Release>, String> {
    #[cfg(windows)]
    {
        let script = format!(
            "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12\n\
             try {{\n\
               $r = Invoke-RestMethod -UseBasicParsing -TimeoutSec 15 -Headers @{{ 'User-Agent' = 'FlashHealth'; 'Accept' = 'application/vnd.github+json' }} -Uri 'https://api.github.com/repos/{repo}/releases/latest'\n\
               \"tag=$($r.tag_name)\"\n\
               \"page=$($r.html_url)\"\n\
               foreach ($a in $r.assets) {{ if ($a.name -like '*Setup*.exe') {{ \"asset=$($a.name)|$($a.browser_download_url)\" }} }}\n\
             }} catch {{ \"error=$($_.Exception.Message)\" }}",
            repo = REPO
        );
        let out = crate::disk::windows::run_powershell(&script, 30);
        if let Some(line) = out.lines().find(|l| l.starts_with("error=")) {
            let msg = line.trim_start_matches("error=").trim();
            return Err(if msg.contains("404") {
                "No public release was found on GitHub".to_string()
            } else {
                format!("Couldn't reach GitHub: {}", msg)
            });
        }
        let rel = parse(&out).ok_or_else(|| "Couldn't reach GitHub".to_string())?;
        if is_newer(&rel.version, env!("CARGO_PKG_VERSION")) {
            Ok(Some(rel))
        } else {
            Ok(None)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = parse("");
        Err("Update checks only work on Windows".into())
    }
}

/// Download the release's setup to %TEMP% and start it. The setup closes
/// Flash Health itself before replacing the files.
pub fn download_and_run(rel: &Release) -> Result<(), String> {
    let url = rel.setup_url.clone().ok_or("This release has no setup .exe to download")?;
    let name = rel
        .setup_name
        .clone()
        .unwrap_or_else(|| format!("FlashHealth-Setup-{}.exe", rel.version));
    let dest = std::env::temp_dir().join(name);
    #[cfg(windows)]
    {
        let script = format!(
            "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12\n\
             $ProgressPreference = 'SilentlyContinue'\n\
             try {{ Invoke-WebRequest -UseBasicParsing -TimeoutSec 300 -Headers @{{ 'User-Agent' = 'FlashHealth' }} -Uri '{}' -OutFile '{}'; 'ok' }} catch {{ \"error=$($_.Exception.Message)\" }}",
            url.replace('\'', "''"),
            dest.display().to_string().replace('\'', "''")
        );
        let out = crate::disk::windows::run_powershell(&script, 320);
        if !out.lines().any(|l| l.trim() == "ok") || !dest.exists() {
            let msg = out
                .lines()
                .find_map(|l| l.strip_prefix("error="))
                .unwrap_or("the download did not finish")
                .trim()
                .to_string();
            return Err(format!("Download failed: {}", msg));
        }
        std::process::Command::new(&dest)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Couldn't start the setup: {}", e))
    }
    #[cfg(not(windows))]
    {
        let _ = (url, dest);
        Err("Updates only work on Windows".into())
    }
}

/// Open a web page in the default browser.
pub fn open_url(url: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer.exe").arg(url).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("v1.1.3", "1.1.2"));
        assert!(is_newer("1.2.0", "1.1.9"));
        assert!(is_newer("1.10.0", "1.9.0"));
        assert!(!is_newer("v1.1.2", "1.1.2"));
        assert!(!is_newer("1.1.1", "1.1.2"));
        assert!(is_newer("2", "1.9.9"));
    }

    #[test]
    fn parses_release() {
        let r = parse(
            "tag=v1.2.0\npage=https://github.com/x/y/releases/tag/v1.2.0\n\
             asset=FlashHealth-Setup-1.2.0.exe|https://github.com/x/y/releases/download/v1.2.0/FlashHealth-Setup-1.2.0.exe\n",
        )
        .unwrap();
        assert_eq!(r.version, "1.2.0");
        assert_eq!(r.setup_name.as_deref(), Some("FlashHealth-Setup-1.2.0.exe"));
        assert!(parse("page=x").is_none());
    }
}
