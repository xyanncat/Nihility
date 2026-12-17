use sha2::{Digest, Sha256};
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const RELEASES_LATEST_API: &str = "https://api.github.com/repos/xyanncat/Nihility/releases/latest";
const MAX_SUMS_BYTES: usize = 256 * 1024;
const MAX_BINARY_BYTES: u64 = 128 * 1024 * 1024;

struct InstallConfig {
    h264: bool,
    update_only: bool,
    silent: bool,
    uninstall: bool,
}

fn print_usage() {
    println!(
        "Nihility Installer & Auto-Updater v{}\n\n\
         USAGE:\n  nihility-installer [OPTIONS]\n\n\
         OPTIONS:\n  \
           --h264       Install opt-in H.264 build\n  \
           --update     Check for updates and update if newer\n  \
           --silent     Suppress interactive prompts\n  \
           --uninstall  Remove browser binary, shortcuts, and auto-updater\n  \
           --help       Show this help message",
        env!("CARGO_PKG_VERSION")
    );
}

fn parse_args() -> InstallConfig {
    let mut cfg = InstallConfig {
        h264: false,
        update_only: false,
        silent: false,
        uninstall: false,
    };
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--h264" => cfg.h264 = true,
            "--update" => cfg.update_only = true,
            "--silent" => cfg.silent = true,
            "--uninstall" => cfg.uninstall = true,
            "--help" | "-h" => {
                print_usage();
                std::process::exit(0);
            }
            _ => {}
        }
    }
    cfg
}

fn is_valid_release_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 48
        && !tag.contains("..")
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn validate_https_download_url(raw: &str) -> Result<(), String> {
    if !raw.starts_with("https://") {
        return Err("Refusing non-HTTPS download URL".to_string());
    }
    let host = raw
        .strip_prefix("https://")
        .and_then(|s| s.split('/').next())
        .unwrap_or("")
        .to_ascii_lowercase();
    let allowed = host == "github.com"
        || host == "api.github.com"
        || host.ends_with(".githubusercontent.com")
        || host.ends_with(".github.com");
    if !allowed {
        return Err(format!("Blocked unexpected download host: {host}"));
    }
    Ok(())
}

fn browser_asset_name_for_os(is_windows: bool, h264: bool) -> &'static str {
    if is_windows {
        if h264 {
            "nihility-windows-x86_64-h264.exe"
        } else {
            "nihility-windows-x86_64.exe"
        }
    } else if h264 {
        "nihility-linux-x86_64-h264"
    } else {
        "nihility-linux-x86_64"
    }
}

fn expected_browser_asset_name(h264: bool) -> &'static str {
    browser_asset_name_for_os(cfg!(target_os = "windows"), h264)
}

fn build_agent_with_proxy(use_env_proxy: bool) -> ureq::Agent {
    let mut builder =
        ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(180)));
    if !use_env_proxy {
        builder = builder.proxy(None);
    }
    #[cfg(target_os = "windows")]
    let builder = builder.tls_config(
        ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build(),
    );
    builder.build().into()
}

fn build_agent() -> ureq::Agent {
    build_agent_with_proxy(true)
}

fn fetch_latest_release(agent: &ureq::Agent, asset_name: &str) -> Result<(String, String, String), String> {
    let mut resp = agent
        .get(RELEASES_LATEST_API)
        .header("User-Agent", "Nihility-Installer/1.0")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("Failed checking latest release: {e}"))?;
    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Failed reading release JSON: {e}"))?;
    let val: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| format!("Invalid GitHub release JSON: {e}"))?;

    let tag = val["tag_name"]
        .as_str()
        .ok_or_else(|| "Release missing tag_name".to_string())?
        .trim()
        .to_string();
    if !is_valid_release_tag(&tag) {
        return Err(format!("Unsafe release tag rejected: {tag}"));
    }

    let assets = val["assets"]
        .as_array()
        .ok_or_else(|| "Release missing assets list".to_string())?;
    let mut bin_url = None;
    let mut sums_url = None;
    for asset in assets {
        let Some(name) = asset["name"].as_str() else {
            continue;
        };
        let Some(dl) = asset["browser_download_url"].as_str() else {
            continue;
        };
        if name == asset_name {
            validate_https_download_url(dl)?;
            bin_url = Some(dl.to_string());
        } else if name == "SHA256SUMS.txt" {
            validate_https_download_url(dl)?;
            sums_url = Some(dl.to_string());
        }
    }

    let b = bin_url.ok_or_else(|| format!("Asset {asset_name} not found in release {tag}"))?;
    let s = sums_url.ok_or_else(|| format!("SHA256SUMS.txt not found in release {tag}"))?;
    Ok((tag, b, s))
}

fn parse_sha256_for_asset(sums_txt: &str, asset_name: &str) -> Option<String> {
    for line in sums_txt.lines() {
        let trimmed = line.trim();
        let Some((hash, rest)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let file_part = rest.trim().trim_start_matches('*');
        if file_part == asset_name
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn ct_eq_hex(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn download_and_verify(
    agent: &ureq::Agent,
    bin_url: &str,
    expected_hash: &str,
    tmp_path: &Path,
) -> Result<u64, String> {
    let resp = agent
        .get(bin_url)
        .header("User-Agent", "Nihility-Installer/1.0")
        .call()
        .map_err(|e| format!("Binary download failed: {e}"))?;

    let mut reader = resp.into_body().into_reader().take(MAX_BINARY_BYTES + 1);
    let mut out = File::create(tmp_path)
        .map_err(|e| format!("Failed creating staging file {}: {e}", tmp_path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Download read interrupted: {e}"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_BINARY_BYTES {
            let _ = fs::remove_file(tmp_path);
            return Err("Downloaded binary exceeded 128 MiB safety cap".to_string());
        }
        out.write_all(&buf[..n])
            .map_err(|e| format!("Disk write error: {e}"))?;
        hasher.update(&buf[..n]);
    }
    out.flush().map_err(|e| format!("Disk flush error: {e}"))?;
    drop(out);

    let actual_hash = format!("{:x}", hasher.finalize());
    if !ct_eq_hex(&actual_hash, expected_hash) {
        let _ = fs::remove_file(tmp_path);
        return Err(format!(
            "SHA-256 verification failed! Expected {expected_hash}, got {actual_hash}"
        ));
    }
    Ok(total)
}

fn install_dirs() -> Result<(PathBuf, PathBuf, PathBuf), String> {
    #[cfg(target_os = "windows")]
    {
        let base = env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| "LOCALAPPDATA is not set".to_string())?
            .join("Nihility");
        let bin = base.join("nihility.exe");
        let updater = base.join("nihility-updater.exe");
        Ok((base, bin, updater))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is not set".to_string())?;
        let data = home.join(".local/share/nihility");
        let bin = home.join(".local/bin/nihility");
        let updater = home.join(".local/bin/nihility-updater");
        Ok((data, bin, updater))
    }
}

fn replace_binary(tmp_path: &Path, target_bin: &Path) -> Result<(), String> {
    if let Some(parent) = target_bin.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed creating dir: {e}"))?;
    }
    #[cfg(target_os = "windows")]
    {
        if target_bin.exists() {
            let backup = target_bin.with_extension("exe.old");
            let _ = fs::remove_file(&backup);
            let _ = fs::rename(target_bin, &backup);
        }
        fs::rename(tmp_path, target_bin)
            .map_err(|e| format!("Failed moving binary to {}: {e}", target_bin.display()))?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tmp_path, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("Failed chmod +x: {e}"))?;
        fs::rename(tmp_path, target_bin)
            .map_err(|e| format!("Failed moving binary to {}: {e}", target_bin.display()))?;
    }
    Ok(())
}

fn register_auto_updater_and_shortcuts(
    data_dir: &Path,
    browser_bin: &Path,
    updater_bin: &Path,
    h264: bool,
) {
    if let Ok(exe) = env::current_exe() {
        if exe != updater_bin {
            if let Some(p) = updater_bin.parent() {
                let _ = fs::create_dir_all(p);
            }
            let _ = fs::copy(&exe, updater_bin);
            #[cfg(not(target_os = "windows"))]
            if let Ok(meta) = fs::metadata(updater_bin) {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = meta.permissions();
                perms.set_mode(0o755);
                let _ = fs::set_permissions(updater_bin, perms);
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let update_args = if h264 {
            "--update --silent --h264"
        } else {
            "--update --silent"
        };
        let updater_str = updater_bin.to_string_lossy();
        let _ = Command::new("schtasks")
            .args([
                "/Create",
                "/F",
                "/SC",
                "DAILY",
                "/ST",
                "03:00",
                "/TN",
                "NihilityAutoUpdate",
                "/TR",
                &format!("\"{updater_str}\" {update_args}"),
            ])
            .output();

        if let Some(appdata) = env::var_os("APPDATA") {
            let shortcut = PathBuf::from(appdata)
                .join("Microsoft/Windows/Start Menu/Programs/Nihility.lnk");
            if let Some(parent) = shortcut.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let browser_str = browser_bin.to_string_lossy().replace('\'', "''");
            let ps_script = format!(
                "$ws = New-Object -ComObject WScript.Shell; $s = $ws.CreateShortcut('{}'); $s.TargetPath = '{}'; $s.IconLocation = '{},0'; $s.WorkingDirectory = '{}'; $s.Description = 'Nihility Pure-Rust Private Browser'; $s.Save()",
                shortcut.to_string_lossy().replace('\'', "''"),
                browser_str,
                browser_str,
                data_dir.to_string_lossy().replace('\'', "''")
            );
            let _ = Command::new("powershell")
                .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_script])
                .output();
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = data_dir;
        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            let app_dir = home.join(".local/share/applications");
            let _ = fs::create_dir_all(&app_dir);
            let desktop = format!(
                "[Desktop Entry]\nName=Nihility\nComment=Zero-Log Pure-Rust Private Browser\nExec={} %u\nTerminal=false\nType=Application\nCategories=Network;WebBrowser;\n",
                browser_bin.display()
            );
            let _ = fs::write(app_dir.join("nihility.desktop"), desktop);

            let sd_dir = home.join(".config/systemd/user");
            let _ = fs::create_dir_all(&sd_dir);
            let flag = if h264 { " --h264" } else { "" };
            let service = format!(
                "[Unit]\nDescription=Nihility Browser Auto-Updater\n\n[Service]\nType=oneshot\nExecStart={} --update --silent{}\n",
                updater_bin.display(),
                flag
            );
            let timer = "[Unit]\nDescription=Daily Nihility Browser Update Check\n\n[Timer]\nOnCalendar=daily\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n";
            let _ = fs::write(sd_dir.join("nihility-updater.service"), service);
            let _ = fs::write(sd_dir.join("nihility-updater.timer"), timer);
            let _ = Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .output();
            let _ = Command::new("systemctl")
                .args(["--user", "enable", "--now", "nihility-updater.timer"])
                .output();
        }
    }
}

fn run_uninstall() -> Result<(), String> {
    let (data_dir, bin_path, updater_path) = install_dirs()?;
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("schtasks")
            .args(["/Delete", "/TN", "NihilityAutoUpdate", "/F"])
            .output();
        if let Some(appdata) = env::var_os("APPDATA") {
            let _ = fs::remove_file(
                PathBuf::from(appdata).join("Microsoft/Windows/Start Menu/Programs/Nihility.lnk"),
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = Command::new("systemctl")
            .args(["--user", "disable", "--now", "nihility-updater.timer"])
            .output();
        if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
            let _ = fs::remove_file(home.join(".local/share/applications/nihility.desktop"));
            let _ = fs::remove_file(home.join(".config/systemd/user/nihility-updater.service"));
            let _ = fs::remove_file(home.join(".config/systemd/user/nihility-updater.timer"));
        }
    }
    let _ = fs::remove_file(&bin_path);
    let _ = fs::remove_file(&updater_path);
    let _ = fs::remove_dir_all(&data_dir);
    println!("Nihility Browser uninstalled.");
    Ok(())
}

fn run_installer() -> Result<(), String> {
    let cfg = parse_args();
    if cfg.uninstall {
        return run_uninstall();
    }

    let (data_dir, browser_bin, updater_bin) = install_dirs()?;
    fs::create_dir_all(&data_dir).map_err(|e| format!("Failed creating install dir: {e}"))?;

    let asset_name = expected_browser_asset_name(cfg.h264);
    let variant_file = data_dir.join("variant.txt");
    let effective_h264 = if cfg.update_only && !cfg.h264 {
        fs::read_to_string(&variant_file)
            .map(|s| s.trim() == "h264")
            .unwrap_or(false)
    } else {
        cfg.h264
    };
    let asset_name = if effective_h264 != cfg.h264 {
        expected_browser_asset_name(effective_h264)
    } else {
        asset_name
    };

    if !cfg.silent {
        println!("Nihility Installer & Auto-Updater");
        println!("[1/4] Checking latest release ({asset_name})...");
    }

    let agent = build_agent();
    let (tag, bin_url, sums_url) = fetch_latest_release(&agent, asset_name)?;
    let version_file = data_dir.join("version.txt");
    let current_tag = fs::read_to_string(&version_file).unwrap_or_default();

    if cfg.update_only && current_tag.trim() == tag && browser_bin.exists() {
        if !cfg.silent {
            println!("Already running latest Nihility {tag}.");
        }
        return Ok(());
    }

    if !cfg.silent {
        println!("[2/4] Downloading SHA256SUMS.txt & {tag}...");
    }
    let mut sums_resp = agent
        .get(&sums_url)
        .header("User-Agent", "Nihility-Installer/1.0")
        .call()
        .map_err(|e| format!("Failed downloading SHA256SUMS.txt: {e}"))?;
    let mut sums_bytes = Vec::new();
    sums_resp
        .body_mut()
        .as_reader()
        .take((MAX_SUMS_BYTES + 1) as u64)
        .read_to_end(&mut sums_bytes)
        .map_err(|e| format!("Failed reading SHA256SUMS.txt: {e}"))?;
    if sums_bytes.len() > MAX_SUMS_BYTES {
        return Err("SHA256SUMS.txt exceeds safety size cap".to_string());
    }
    let sums_txt = String::from_utf8_lossy(&sums_bytes);
    let expected_hash = parse_sha256_for_asset(&sums_txt, asset_name)
        .ok_or_else(|| format!("SHA256SUMS.txt missing checksum for {asset_name}"))?;

    let tmp_path = browser_bin.with_extension("download.tmp");
    let written = download_and_verify(&agent, &bin_url, &expected_hash, &tmp_path)?;

    if !cfg.silent {
        println!(
            "[3/4] Verified SHA-256 ({} MB). Installing...",
            written / (1024 * 1024)
        );
    }
    replace_binary(&tmp_path, &browser_bin)?;
    fs::write(&version_file, &tag).map_err(|e| format!("Failed writing version file: {e}"))?;
    let _ = fs::write(
        &variant_file,
        if effective_h264 { "h264" } else { "standard" },
    );

    if !cfg.silent {
        println!("[4/4] Registering automatic updater & launcher...");
    }
    register_auto_updater_and_shortcuts(&data_dir, &browser_bin, &updater_bin, effective_h264);

    if !cfg.silent {
        println!(
            "\nNihility {tag} installed at {}\nAuto-updater installed at {}",
            browser_bin.display(),
            updater_bin.display()
        );
        if !cfg.update_only {
            print!("Launch Nihility now? [Y/n]: ");
            let _ = io::stdout().flush();
            let mut input = String::new();
            if io::stdin().read_line(&mut input).is_ok() {
                let t = input.trim().to_ascii_lowercase();
                if t.is_empty() || t == "y" || t == "yes" {
                    let mut cmd = Command::new(&browser_bin);
                    #[cfg(target_os = "windows")]
                    {
                        use std::os::windows::process::CommandExt;
                        const DETACHED_PROCESS: u32 = 0x0000_0008;
                        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
                        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
                    }
                    if let Err(e) = cmd.spawn() {
                        eprintln!("Failed launching {}: {e}", browser_bin.display());
                        if !cfg.silent {
                            pause_before_exit();
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn pause_before_exit() {
    eprint!("Press Enter to close...");
    let _ = io::stderr().flush();
    let mut buf = String::new();
    let _ = io::stdin().read_line(&mut buf);
}

fn format_panic_payload(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

fn main() {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_installer));
    let err_msg = match outcome {
        Ok(Ok(())) => return,
        Ok(Err(err)) => err,
        Err(payload) => format!("unexpected panic: {}", format_panic_payload(payload)),
    };
    eprintln!("Nihility Installer error: {err_msg}");
    let is_silent = env::args().any(|a| a == "--silent");
    if !is_silent {
        pause_before_exit();
    }
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_safe_release_tags_and_urls() {
        assert!(is_valid_release_tag("v3.0.0"));
        assert!(is_valid_release_tag("v3.1.0-rc1"));
        assert!(!is_valid_release_tag(""));
        assert!(!is_valid_release_tag("../v3.0.0"));
        assert!(!is_valid_release_tag("v3.0.0/extra"));

        assert!(validate_https_download_url(
            "https://github.com/xyanncat/Nihility/releases/download/v3.0.0/nihility-windows-x86_64.exe"
        )
        .is_ok());
        assert!(validate_https_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123"
        )
        .is_ok());
        assert!(validate_https_download_url(
            "http://github.com/xyanncat/Nihility/releases/download/v3.0.0/file"
        )
        .is_err());
        assert!(validate_https_download_url("https://evil.example/payload.exe").is_err());
    }

    #[test]
    fn parses_sha256sums_and_compares_constant_time() {
        let sample = "\
5a3ed6e0cd4f39d6991abc7d484ac85006410003350f0826398ec57014d76894  nihility-linux-x86_64
c54a63b799eb5207908ccb0fba773f07766569eeed9763773e720ad680486b5f *nihility-windows-x86_64.exe
";
        assert_eq!(
            parse_sha256_for_asset(sample, "nihility-linux-x86_64").as_deref(),
            Some("5a3ed6e0cd4f39d6991abc7d484ac85006410003350f0826398ec57014d76894")
        );
        assert_eq!(
            parse_sha256_for_asset(sample, "nihility-windows-x86_64.exe").as_deref(),
            Some("c54a63b799eb5207908ccb0fba773f07766569eeed9763773e720ad680486b5f")
        );
        assert!(parse_sha256_for_asset(sample, "missing.exe").is_none());
        assert!(ct_eq_hex(
            "c54a63b799eb5207908ccb0fba773f07766569eeed9763773e720ad680486b5f",
            "c54a63b799eb5207908ccb0fba773f07766569eeed9763773e720ad680486b5f"
        ));
        assert!(!ct_eq_hex(
            "c54a63b799eb5207908ccb0fba773f07766569eeed9763773e720ad680486b5f",
            "0000000000000000000000000000000000000000000000000000000000000000"
        ));
    }

    #[test]
    fn build_agent_does_not_panic_on_https_request() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback port");
        let port = listener.local_addr().expect("local addr").port();
        let accepted = Arc::new(AtomicBool::new(false));
        let accepted_clone = Arc::clone(&accepted);
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_clone = Arc::clone(&shutdown);
        let handle = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                if !shutdown_clone.load(Ordering::SeqCst) {
                    accepted_clone.store(true, Ordering::SeqCst);
                }
                drop(stream);
            }
        });

        let agent = build_agent_with_proxy(false);
        let url = format!("https://127.0.0.1:{port}/");
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| agent.get(&url).call()));
        if !accepted.load(Ordering::SeqCst) {
            shutdown.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        }
        let _ = handle.join();

        assert!(
            result.is_ok(),
            "build_agent() panicked during HTTPS request (likely missing TLS provider)"
        );
        assert!(
            accepted.load(Ordering::SeqCst),
            "expected test listener to accept loopback connection from agent"
        );
        assert!(
            result.unwrap().is_err(),
            "HTTPS request against immediate-EOF loopback TLS server should return Err"
        );
    }

    #[test]
    fn asset_name_selection_matches_release_workflow() {
        assert_eq!(
            browser_asset_name_for_os(true, false),
            "nihility-windows-x86_64.exe"
        );
        assert_eq!(
            browser_asset_name_for_os(true, true),
            "nihility-windows-x86_64-h264.exe"
        );
        assert_eq!(
            browser_asset_name_for_os(false, false),
            "nihility-linux-x86_64"
        );
        assert_eq!(
            browser_asset_name_for_os(false, true),
            "nihility-linux-x86_64-h264"
        );

        #[cfg(target_os = "windows")]
        {
            assert_eq!(
                expected_browser_asset_name(false),
                "nihility-windows-x86_64.exe"
            );
            assert_eq!(
                expected_browser_asset_name(true),
                "nihility-windows-x86_64-h264.exe"
            );
        }
        #[cfg(not(target_os = "windows"))]
        {
            assert_eq!(expected_browser_asset_name(false), "nihility-linux-x86_64");
            assert_eq!(
                expected_browser_asset_name(true),
                "nihility-linux-x86_64-h264"
            );
        }
    }
}
