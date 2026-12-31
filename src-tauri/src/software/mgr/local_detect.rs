use super::config::{is_pid_alive, probe_bin_version, read_version_running_state};
use super::paths::{
    default_install_root, find_binary_in_dir, find_cli_in_dirs, pid_file_for, root_dir,
};
use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::time::Instant;

#[derive(Clone, Debug)]
pub(super) struct LocalMysqlInfo {
    pub(super) version_key: String,
    pub(super) label: String,
    pub(super) install_dir: PathBuf,
    pub(super) bin_path: PathBuf,
    pub(super) config_path: Option<PathBuf>,
    pub(super) service_name: Option<String>,
    pub(super) port: Option<u16>,
    pub(super) running: bool,
    pub(super) pid: Option<u32>,
}

#[derive(Clone, Debug)]
struct DiscoveredRaw {
    bin_path: PathBuf,
    service_name: Option<String>,
    defaults_file: Option<PathBuf>,
}

static LOCAL_MYSQL_SCAN_CACHE: LazyLock<Mutex<Option<(Instant, Vec<DiscoveredRaw>)>>> =
    LazyLock::new(|| Mutex::new(None));

fn norm_path_key(p: &Path) -> String {
    let s = fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .to_string();
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
    #[cfg(windows)]
    {
        trimmed.replace('/', "\\").to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

fn is_xboard_managed(bin: &Path) -> bool {
    let bin_key = norm_path_key(bin);
    let default_apps = norm_path_key(&root_dir().join("apps"));
    if bin_key.starts_with(&default_apps) {
        return true;
    }
    let custom_root = default_install_root();
    let custom_mysql = norm_path_key(&custom_root.join("mysql"));
    if bin_key.starts_with(&custom_mysql) {
        return true;
    }
    let custom_apps = norm_path_key(&custom_root.join("apps"));
    if bin_key.starts_with(&custom_apps) {
        return true;
    }
    false
}

fn infer_install_dir(bin: &Path) -> PathBuf {
    let parent = bin.parent().unwrap_or(bin);
    if parent
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case("bin") || n.eq_ignore_ascii_case("sbin"))
        .unwrap_or(false)
    {
        parent.parent().unwrap_or(parent).to_path_buf()
    } else {
        parent.to_path_buf()
    }
}

fn short_hash(input: &str) -> String {
    let mut h = Sha256::new();
    h.update(input.as_bytes());
    let digest = h.finalize();
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

fn parse_ini_port(path: &Path) -> Option<u16> {
    let text = fs::read_to_string(path).ok()?;
    let mut in_mysqld = false;
    let mut any_port: Option<u16> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let sec = line[1..line.len() - 1].trim().to_ascii_lowercase();
            in_mysqld = sec == "mysqld" || sec == "mariadb" || sec == "mariadbd";
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim().eq_ignore_ascii_case("port") {
                let val = v
                    .split(['#', ';'])
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'');
                if let Ok(p) = val.parse::<u16>() {
                    if p > 0 {
                        if in_mysqld {
                            return Some(p);
                        }
                        if any_port.is_none() {
                            any_port = Some(p);
                        }
                    }
                }
            }
        }
    }
    any_port
}

fn locate_local_mysql_config(
    install_dir: &Path,
    defaults_file: Option<&Path>,
    ver: &str,
) -> Option<PathBuf> {
    if let Some(df) = defaults_file {
        if df.is_file() {
            return Some(df.to_path_buf());
        }
    }
    let candidates = [
        install_dir.join("my.ini"),
        install_dir.join("my.cnf"),
        install_dir.join("data").join("my.ini"),
        install_dir.join("data").join("my.cnf"),
        install_dir.join("etc").join("my.cnf"),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(prog_data) = std::env::var("ProgramData") {
            let major_minor: String = ver.split('.').take(2).collect::<Vec<_>>().join(".");
            if !major_minor.is_empty() {
                let pd = PathBuf::from(prog_data)
                    .join("MySQL")
                    .join(format!("MySQL Server {major_minor}"))
                    .join("my.ini");
                if pd.is_file() {
                    return Some(pd);
                }
            }
        }
    }
    let _ = ver;
    None
}

#[cfg(windows)]
fn extract_defaults_file_from_cmdline(cmd: &str) -> Option<PathBuf> {
    let lower = cmd.to_ascii_lowercase();
    let idx = lower.find("--defaults-file=")?;
    let rest = &cmd[idx + "--defaults-file=".len()..];
    let path_str = if let Some(after_q) = rest.strip_prefix('"') {
        after_q.split('"').next().unwrap_or("")
    } else {
        // Handle "--defaults-file=C:\Program Files\...\my.ini" where outer quote was before --defaults-file
        let trimmed = rest.trim_end_matches('"');
        if let Some(end_q) = trimmed.find('"') {
            &trimmed[..end_q]
        } else if let Some(next_flag) = trimmed.find(" --") {
            trimmed[..next_flag].trim()
        } else {
            trimmed.trim()
        }
    };
    let clean = path_str.trim().trim_matches('"');
    if clean.is_empty() {
        None
    } else {
        Some(PathBuf::from(clean))
    }
}

#[cfg(windows)]
fn extract_exe_from_image_path(img: &str) -> Option<PathBuf> {
    let s = img.trim();
    if let Some(after_q) = s.strip_prefix('"') {
        let exe = after_q.split('"').next()?;
        let p = PathBuf::from(exe.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    // Unquoted path ending in mysqld.exe
    let lower = s.to_ascii_lowercase();
    if let Some(pos) = lower.find("mysqld.exe") {
        let exe = s[..pos + "mysqld.exe".len()].trim().trim_matches('"');
        let p = PathBuf::from(exe);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[cfg(windows)]
fn scan_windows_registry_mysql() -> Vec<DiscoveredRaw> {
    let mut out = Vec::new();
    let Ok(res) = sys_cmd("reg")
        .args([
            "query",
            r"HKLM\SYSTEM\CurrentControlSet\Services",
            "/f",
            "mysqld",
            "/d",
            "/s",
        ])
        .output()
    else {
        return out;
    };
    let text = String::from_utf8_lossy(&res.stdout);
    let mut cur_key = String::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("HKEY_LOCAL_MACHINE\\") {
            cur_key = line.to_string();
            continue;
        }
        let prefix = r"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Services\";
        let Some(sub) = cur_key.strip_prefix(prefix) else {
            continue;
        };
        if !sub.contains('\\') {
            // Direct Windows service key, e.g. MySQL80, MariaDB
            if line.starts_with("ImagePath") {
                if let Some(val_start) = line.find("REG_") {
                    let after_type = &line[val_start..];
                    if let Some(ws) = after_type.find(char::is_whitespace) {
                        let val = after_type[ws..].trim();
                        if let Some(bin) = extract_exe_from_image_path(val) {
                            let df = extract_defaults_file_from_cmdline(val);
                            out.push(DiscoveredRaw {
                                bin_path: bin,
                                service_name: Some(sub.to_string()),
                                defaults_file: df,
                            });
                        }
                    }
                }
            }
        } else if sub.to_ascii_lowercase().contains("firewallrules") {
            // Firewall rule App=...mysqld.exe reveals local portable installs (e.g. phpStudy/Laragon)
            if let Some(app_pos) = line.find("|App=") {
                let after_app = &line[app_pos + 5..];
                let exe = after_app.split('|').next().unwrap_or("").trim();
                if exe.to_ascii_lowercase().ends_with("mysqld.exe") {
                    let p = PathBuf::from(exe);
                    if p.is_file() {
                        out.push(DiscoveredRaw {
                            bin_path: p,
                            service_name: None,
                            defaults_file: None,
                        });
                    }
                }
            }
        }
    }
    out
}

#[cfg(windows)]
fn scan_common_windows_mysql_dirs() -> Vec<DiscoveredRaw> {
    let mut out = Vec::new();
    let parents = [
        r"C:\Program Files\MySQL",
        r"C:\Program Files (x86)\MySQL",
        r"C:\Program Files",
        r"C:\xampp",
        r"C:\laragon\bin\mysql",
        r"C:\phpstudy_pro\Extensions",
        r"D:\phpstudy_pro\Extensions",
    ];
    for parent_str in parents {
        let parent = Path::new(parent_str);
        let Ok(entries) = fs::read_dir(parent) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !(name.contains("mysql") || name.contains("mariadb")) {
                continue;
            }
            if let Some(bin) = find_binary_in_dir(&p, "mysqld.exe", 2) {
                out.push(DiscoveredRaw {
                    bin_path: bin,
                    service_name: None,
                    defaults_file: None,
                });
            }
        }
    }
    out
}

#[cfg(not(windows))]
fn scan_common_unix_mysql_dirs() -> Vec<DiscoveredRaw> {
    let mut out = Vec::new();
    let candidates = [
        "/usr/local/mysql/bin/mysqld",
        "/opt/homebrew/opt/mysql/bin/mysqld",
        "/opt/homebrew/opt/mysql@8.0/bin/mysqld",
        "/opt/homebrew/opt/mysql@8.4/bin/mysqld",
        "/opt/homebrew/opt/mariadb/bin/mysqld",
        "/usr/sbin/mysqld",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            out.push(DiscoveredRaw {
                bin_path: p,
                service_name: None,
                defaults_file: None,
            });
        }
    }
    out
}

/// 读取指定进程的可执行文件路径（Win32 调用，毫秒级，不启动外部命令）。
#[cfg(windows)]
fn query_process_image_path(pid: u32) -> Option<PathBuf> {
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut core::ffi::c_void;
        fn QueryFullProcessImageNameW(
            handle: *mut core::ffi::c_void,
            flags: u32,
            buf: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: *mut core::ffi::c_void) -> i32;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut size);
        let _ = CloseHandle(handle);
        if ok == 0 || size == 0 {
            return None;
        }
        let s = String::from_utf16_lossy(&buf[..size as usize]);
        let trimmed = s.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(trimmed))
        }
    }
}

/// 通过 tasklist 快速拿到 mysqld.exe 的 PID（约 30ms，不启动 PowerShell）。
#[cfg(windows)]
fn tasklist_mysqld_pids() -> Vec<u32> {
    let Ok(tl) = sys_cmd("tasklist")
        .args(["/FI", "IMAGENAME eq mysqld.exe", "/FO", "CSV", "/NH"])
        .output()
    else {
        return Vec::new();
    };
    let out = String::from_utf8_lossy(&tl.stdout);
    let mut pids = Vec::new();
    for line in out.lines() {
        let trimmed = line.trim().trim_matches('"');
        if !trimmed.to_ascii_lowercase().starts_with("mysqld.exe") {
            continue;
        }
        let mut parts = trimmed.split("\",\"");
        let _name = parts.next();
        if let Some(pid_part) = parts.next() {
            if let Ok(pid) = pid_part.trim().trim_matches('"').parse::<u32>() {
                if pid > 0 && !pids.contains(&pid) {
                    pids.push(pid);
                }
            }
        }
    }
    pids
}

/// 兜底：仅对无法用 Win32 读取路径的 PID（如 SYSTEM 服务或跨用户进程）调用一次 WMI。
#[cfg(windows)]
fn wmi_mysqld_processes(pids: &[u32]) -> Vec<(u32, String, PathBuf, String)> {
    if pids.is_empty() {
        return Vec::new();
    }
    let filter = pids
        .iter()
        .map(|p| format!("ProcessId={p}"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let ps = format!(
        "Get-CimInstance Win32_Process -Filter \"{filter}\" | ForEach-Object {{ \"$($_.ProcessId)`t$($_.ExecutablePath)`t$($_.CommandLine)\" }}"
    );
    let Ok(out) = sys_cmd("powershell")
        .args(["-NoProfile", "-Command", &ps])
        .output()
    else {
        return Vec::new();
    };
    let mut res = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let parts: Vec<&str> = line.splitn(3, '\t').collect();
        if parts.len() >= 2 {
            if let Ok(pid) = parts[0].trim().parse::<u32>() {
                let exe_str = parts[1].trim();
                if !exe_str.is_empty() {
                    let exe = PathBuf::from(exe_str);
                    let cmd = parts.get(2).copied().unwrap_or("").trim().to_string();
                    res.push((pid, norm_path_key(&exe), exe, cmd));
                }
            }
        }
    }
    res
}

/// Returns (pid, normalized_exe_path, raw_exe_path, cmdline) for running mysqld processes.
/// `skip_pids` 是已由 Windows 服务状态覆盖的 PID，避免为它们再查进程路径。
#[cfg(windows)]
fn list_running_mysqld_processes(skip_pids: &HashSet<u32>) -> Vec<(u32, String, PathBuf, String)> {
    let pids = tasklist_mysqld_pids();
    if pids.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut unresolved: Vec<u32> = Vec::new();
    for pid in pids {
        if skip_pids.contains(&pid) {
            continue;
        }
        match query_process_image_path(pid) {
            Some(exe) if exe.is_file() => {
                let key = norm_path_key(&exe);
                out.push((pid, key, exe, String::new()));
            }
            _ => unresolved.push(pid),
        }
    }
    if !unresolved.is_empty() {
        out.extend(wmi_mysqld_processes(&unresolved));
    }
    out
}

#[cfg(not(windows))]
fn list_running_mysqld_processes(_skip_pids: &HashSet<u32>) -> Vec<(u32, String, PathBuf, String)> {
    Vec::new()
}

#[cfg(windows)]
fn query_windows_service_state(svc_name: &str) -> (bool, Option<u32>) {
    let Ok(out) = sys_cmd("sc").args(["queryex", svc_name]).output() else {
        return (false, None);
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut running = false;
    let mut pid = None;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("STATE") && t.contains("RUNNING") {
            running = true;
        } else if t.starts_with("PID") {
            if let Some((_, v)) = t.split_once(':') {
                if let Ok(p) = v.trim().parse::<u32>() {
                    if p > 0 {
                        pid = Some(p);
                    }
                }
            }
        }
    }
    (running, pid)
}

fn collect_raw_local_mysql(path_dirs: &[PathBuf]) -> Vec<DiscoveredRaw> {
    {
        let guard = LOCAL_MYSQL_SCAN_CACHE.lock();
        if let Some((ts, cached)) = guard.as_ref() {
            if ts.elapsed() < Duration::from_secs(30) {
                return cached.clone();
            }
        }
    }

    let mut raw: Vec<DiscoveredRaw> = Vec::new();

    #[cfg(windows)]
    {
        raw.extend(scan_windows_registry_mysql());
        raw.extend(scan_common_windows_mysql_dirs());
    }
    #[cfg(not(windows))]
    {
        raw.extend(scan_common_unix_mysql_dirs());
    }

    if let Some(bin) = find_cli_in_dirs("mysqld.exe", path_dirs) {
        raw.push(DiscoveredRaw {
            bin_path: bin,
            service_name: None,
            defaults_file: None,
        });
    } else if let Some(mysql_cli) = find_cli_in_dirs("mysql.exe", path_dirs) {
        if let Some(parent) = mysql_cli.parent() {
            if let Some(bin) = find_binary_in_dir(parent, "mysqld.exe", 1) {
                raw.push(DiscoveredRaw {
                    bin_path: bin,
                    service_name: None,
                    defaults_file: None,
                });
            }
        }
    }

    // Deduplicate while keeping the richest entry (preferring ones with service_name / defaults_file)
    let mut merged: Vec<DiscoveredRaw> = Vec::new();
    let mut seen_idx: HashMap<String, usize> = HashMap::new();
    for item in raw {
        if !item.bin_path.is_file() || is_xboard_managed(&item.bin_path) {
            continue;
        }
        let key = norm_path_key(&item.bin_path);
        if let Some(&idx) = seen_idx.get(&key) {
            if merged[idx].service_name.is_none() && item.service_name.is_some() {
                merged[idx].service_name = item.service_name;
            }
            if merged[idx].defaults_file.is_none() && item.defaults_file.is_some() {
                merged[idx].defaults_file = item.defaults_file;
            }
        } else {
            seen_idx.insert(key, merged.len());
            merged.push(item);
        }
    }

    *LOCAL_MYSQL_SCAN_CACHE.lock() = Some((Instant::now(), merged.clone()));
    merged
}

pub(super) fn detect_local_mysql_services(path_dirs: &[PathBuf]) -> Vec<LocalMysqlInfo> {
    let mut raw_list = collect_raw_local_mysql(path_dirs);

    // 先查 Windows 服务状态（sc queryex，毫秒级）。服务托管的 mysqld 直接由服务状态判定，
    // 跳过进程路径解析，避免每次刷新都调用 PowerShell/WMI（1~3 秒）。
    let mut service_states: HashMap<String, (bool, Option<u32>)> = HashMap::new();
    #[cfg(windows)]
    for item in &raw_list {
        if let Some(ref svc) = item.service_name {
            service_states
                .entry(svc.clone())
                .or_insert_with(|| query_windows_service_state(svc));
        }
    }
    let skip_pids: HashSet<u32> = service_states
        .values()
        .filter_map(|(running, pid)| if *running { *pid } else { None })
        .collect();

    let running_procs = list_running_mysqld_processes(&skip_pids);

    // Also include any currently-running non-Xboard mysqld process even if not in registry/common dirs
    let mut seen_keys: HashSet<String> = raw_list
        .iter()
        .map(|r| norm_path_key(&r.bin_path))
        .collect();
    for (_, key, exe, cmd) in &running_procs {
        if exe.is_file() && !is_xboard_managed(exe) && seen_keys.insert(key.clone()) {
            #[cfg(windows)]
            let df = extract_defaults_file_from_cmdline(cmd);
            #[cfg(not(windows))]
            let df = {
                let _ = cmd;
                None
            };
            raw_list.push(DiscoveredRaw {
                bin_path: exe.clone(),
                service_name: None,
                defaults_file: df,
            });
        }
    }

    let mut out = Vec::new();
    for item in raw_list {
        let bin_key = norm_path_key(&item.bin_path);
        let install_dir = infer_install_dir(&item.bin_path);
        let ver = probe_bin_version("mysql", &item.bin_path);
        let is_mariadb = bin_key.contains("mariadb")
            || item
                .service_name
                .as_deref()
                .map(|s| s.to_ascii_lowercase().contains("mariadb"))
                .unwrap_or(false);
        let brand = if is_mariadb { "MariaDB" } else { "MySQL" };

        let version_key = if let Some(ref svc) = item.service_name {
            format!("local:svc:{svc}")
        } else {
            format!("local:{}", short_hash(&bin_key))
        };

        let label = if let Some(ref svc) = item.service_name {
            format!("{brand}-{ver} (本机服务 · {svc})")
        } else {
            format!("{brand}-{ver} (本机)")
        };

        // Determine live running state & PID
        let (mut running, mut pid) = read_version_running_state("mysql", &version_key);
        if !running {
            if let Some((proc_pid, _, _, _)) = running_procs.iter().find(|(_, k, _, _)| k == &bin_key)
            {
                running = true;
                pid = Some(*proc_pid);
            }
        }
        #[cfg(windows)]
        if !running {
            if let Some(ref svc) = item.service_name {
                if let Some((true, svc_pid)) = service_states.get(svc) {
                    running = true;
                    pid = *svc_pid;
                }
            }
        }

        let config_path =
            locate_local_mysql_config(&install_dir, item.defaults_file.as_deref(), &ver);
        let port = config_path
            .as_deref()
            .and_then(parse_ini_port)
            .or(Some(3306));

        out.push(LocalMysqlInfo {
            version_key,
            label,
            install_dir,
            bin_path: item.bin_path,
            config_path,
            service_name: item.service_name,
            port,
            running,
            pid,
        });
    }

    // Sort: running first, then Windows services, then by label descending
    out.sort_by(|a, b| {
        b.running
            .cmp(&a.running)
            .then_with(|| b.service_name.is_some().cmp(&a.service_name.is_some()))
            .then_with(|| b.label.cmp(&a.label))
    });
    out
}

pub(super) fn find_local_mysql_by_key(version_key: &str) -> Option<LocalMysqlInfo> {
    let dirs = super::paths::current_path_dirs();
    detect_local_mysql_services(&dirs)
        .into_iter()
        .find(|item| item.version_key == version_key)
}

/// 配置读写专用：只根据缓存的本机发现结果定位配置文件/端口，不枚举进程与服务，
/// 不启动任何外部命令，毫秒级返回（避免点击“配置”转圈 1~3 秒）。
pub(super) fn find_local_mysql_for_config(version_key: &str) -> Option<LocalMysqlInfo> {
    let dirs = super::paths::current_path_dirs();
    for item in collect_raw_local_mysql(&dirs) {
        let bin_key = norm_path_key(&item.bin_path);
        let computed_key = if let Some(ref svc) = item.service_name {
            format!("local:svc:{svc}")
        } else {
            format!("local:{}", short_hash(&bin_key))
        };
        if computed_key != version_key {
            continue;
        }
        let install_dir = infer_install_dir(&item.bin_path);
        let ver = probe_bin_version("mysql", &item.bin_path);
        let config_path =
            locate_local_mysql_config(&install_dir, item.defaults_file.as_deref(), &ver);
        let port = config_path
            .as_deref()
            .and_then(parse_ini_port)
            .or(Some(3306));
        return Some(LocalMysqlInfo {
            version_key: computed_key,
            label: format!("MySQL-{ver}"),
            install_dir,
            bin_path: item.bin_path,
            config_path,
            service_name: item.service_name,
            port,
            running: false,
            pid: None,
        });
    }
    None
}

#[cfg(windows)]
fn is_admin_user() -> bool {
    #[link(name = "shell32")]
    extern "system" {
        fn IsUserAnAdmin() -> i32;
    }
    unsafe { IsUserAnAdmin() != 0 }
}

#[cfg(windows)]
fn validate_service_name(svc: &str) -> Result<String, String> {
    let trimmed = svc.trim();
    if trimmed.is_empty()
        || trimmed.len() > 100
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err(format!("服务名不合法: {svc}"));
    }
    Ok(trimmed.to_string())
}

#[cfg(windows)]
fn run_net_service(action: &str, svc: &str) -> Result<std::process::Output, String> {
    sys_cmd("net")
        .args([action, svc])
        .output()
        .map_err(|e| format!("执行 net {action} {svc} 失败: {e}"))
}

#[cfg(windows)]
fn decode_console_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    // net.exe 在中文系统下按 OEM 代码页（GBK/CP936）输出，直接按 UTF-8 读会乱码
    extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            dw_flags: u32,
            lp_multi_byte_str: *const u8,
            cb_multi_byte: i32,
            lp_wide_char_str: *mut u16,
            cch_wide_char: i32,
        ) -> i32;
    }
    const CP_OEMCP: u32 = 1;
    unsafe {
        let needed = MultiByteToWideChar(
            CP_OEMCP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        );
        if needed <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buf = vec![0u16; needed as usize];
        let written = MultiByteToWideChar(
            CP_OEMCP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            buf.as_mut_ptr(),
            needed,
        );
        if written <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

#[cfg(windows)]
fn net_output_text(out: &std::process::Output) -> String {
    format!(
        "{} {}",
        decode_console_bytes(&out.stdout),
        decode_console_bytes(&out.stderr)
    )
}

/// 通过 UAC 提权执行 `net <action> <svc>`（会弹出 Windows 管理员授权框）。
#[cfg(windows)]
fn run_net_service_elevated(action: &str, svc: &str) -> Result<(), String> {
    let svc = validate_service_name(svc)?;
    let ps = format!(
        "$ErrorActionPreference='Stop'; try {{ $p = Start-Process -Verb RunAs -WindowStyle Hidden -PassThru -Wait -FilePath 'net.exe' -ArgumentList '{action}','{svc}'; exit $p.ExitCode }} catch {{ exit 1223 }}"
    );
    let out = sys_cmd("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps])
        .output()
        .map_err(|e| format!("请求管理员权限失败: {e}"))?;
    let code = out.status.code().unwrap_or(-1);
    if code == 0 {
        return Ok(());
    }
    if code == 1223 {
        return Err("已取消管理员权限授权，请重试；或右键以管理员身份运行 Xboard".into());
    }
    let detail = net_output_text(&out);
    Err(format!(
        "以管理员权限执行 net {action} {svc} 失败（退出码 {code}）：{}",
        detail.trim()
    ))
}

pub(super) fn start_local_mysql(info: &LocalMysqlInfo) -> Result<String, String> {
    if info.running {
        return Ok(format!("{} 已在运行中", info.label));
    }
    #[cfg(windows)]
    if let Some(ref svc) = info.service_name {
        let svc = validate_service_name(svc)?;
        let out = run_net_service("start", &svc)?;
        if out.status.success() {
            return Ok(format!("{} 已启动", info.label));
        }
        // 非管理员：统一尝试 UAC 提权执行（不依赖本地化的错误文案，避免乱码导致误判）
        if !is_admin_user() {
            run_net_service_elevated("start", &svc).map_err(|e| {
                format!("启动 Windows 系统服务「{svc}」失败：{e}")
            })?;
            return Ok(format!("{} 已启动（已通过管理员权限）", info.label));
        }
        let text = net_output_text(&out);
        return Err(format!("启动服务 {svc} 失败: {}", text.trim()));
    }

    let mut args: Vec<String> = Vec::new();
    if let Some(ref cfg) = info.config_path {
        args.push(format!("--defaults-file={}", cfg.to_string_lossy()));
    }
    args.push("--console".into());

    let rt = super::paths::runtime_dir_for("mysql", Some(&info.version_key));
    let _ = fs::create_dir_all(&rt);
    let stdout_log = rt.join("stdout.log");
    let stderr_log = rt.join("stderr.log");
    let pid = super::lifecycle::spawn_detached(
        &info.bin_path,
        &args,
        Some(&info.install_dir),
        &stdout_log,
        &stderr_log,
    )?;

    std::thread::sleep(Duration::from_millis(900));
    if !is_pid_alive(pid) {
        let tail = fs::read_to_string(&stderr_log).unwrap_or_default();
        let snippet: String = tail
            .lines()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(if snippet.trim().is_empty() {
            format!("{} 启动后立即退出，请检查配置文件或端口占用", info.label)
        } else {
            format!("{} 启动失败：\n{}", info.label, snippet.trim())
        });
    }

    let pf = pid_file_for("mysql", &info.version_key);
    if let Some(p) = pf.parent() {
        let _ = fs::create_dir_all(p);
    }
    let _ = fs::write(&pf, pid.to_string());
    Ok(format!("{} 已启动 (PID {pid})", info.label))
}

pub(super) fn stop_local_mysql(info: &LocalMysqlInfo) -> Result<String, String> {
    if !info.running {
        return Ok(format!("{} 未运行", info.label));
    }
    #[cfg(windows)]
    if let Some(ref svc) = info.service_name {
        let svc = validate_service_name(svc)?;
        let out = run_net_service("stop", &svc)?;
        if out.status.success() {
            let _ = fs::remove_file(pid_file_for("mysql", &info.version_key));
            return Ok(format!("{} 已停止", info.label));
        }
        // 非管理员：统一尝试 UAC 提权停止（不依赖本地化的错误文案，避免乱码导致误判）
        if !is_admin_user() {
            run_net_service_elevated("stop", &svc).map_err(|e| {
                format!("停止 Windows 系统服务「{svc}」失败：{e}")
            })?;
            let _ = fs::remove_file(pid_file_for("mysql", &info.version_key));
            return Ok(format!("{} 已停止（已通过管理员权限）", info.label));
        }
        let text = net_output_text(&out);
        return Err(format!("停止服务 {svc} 失败: {}", text.trim()));
    }

    if let Some(pid) = info.pid {
        super::lifecycle::kill_single_instance("mysql", Some(&info.version_key), pid);
    }
    let _ = fs::remove_file(pid_file_for("mysql", &info.version_key));
    Ok(format!("{} 已停止", info.label))
}
