//! Logic launcher: tải version/libs/assets/Java/Fabric/mod, dựng lệnh chạy game.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
#[cfg(windows)]
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub type Res<T> = Result<T, String>;
fn e<E: std::fmt::Display>(x: E) -> String {
    x.to_string()
}

pub const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
/// Mod client-side tối ưu FPS (slug Modrinth). Mod nào chưa có bản cho version đang chọn sẽ tự bỏ qua.
pub const FPS_MODS: &[&str] = &[
    "fabric-api",
    "sodium",
    "lithium",
    "ferrite-core",
    "entityculling",
    "immediatelyfast",
    "modernfix",
];

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Config {
    pub name: String,
    pub version: String,
    pub ram_mb: u32,
    pub server: String,
    pub fps_mods: bool,
    pub close_on_launch: bool,
    pub use_zgc: bool,
    pub force_dgpu: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: "Player".into(),
            version: "26.3".into(),
            ram_mb: default_ram(),
            server: String::new(),
            fps_mods: true,
            close_on_launch: true,
            use_zgc: false,
            force_dgpu: true,
        }
    }
}

pub fn default_ram() -> u32 {
    let total = total_ram_mb();
    if total <= 8192 {
        3072
    } else if total <= 16384 {
        4096
    } else {
        6144
    }
}

#[cfg(windows)]
pub fn total_ram_mb() -> u64 {
    #[repr(C)]
    struct MemStatus {
        length: u32,
        load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page: u64,
        avail_page: u64,
        total_virt: u64,
        avail_virt: u64,
        avail_ext: u64,
    }
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(buf: *mut MemStatus) -> i32;
    }
    let mut m = MemStatus {
        length: std::mem::size_of::<MemStatus>() as u32,
        load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page: 0,
        avail_page: 0,
        total_virt: 0,
        avail_virt: 0,
        avail_ext: 0,
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) };
    if ok != 0 { m.total_phys / 1024 / 1024 } else { 16384 }
}
#[cfg(not(windows))]
pub fn total_ram_mb() -> u64 {
    16384
}

/// Thư mục dữ liệu nằm cạnh file exe (portable, xoá thư mục là gỡ sạch).
pub fn data_dir() -> PathBuf {
    let base = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("data")
}

pub fn load_config() -> Config {
    fs::read_to_string(data_dir().join("config.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_config(c: &Config) {
    let d = data_dir();
    let _ = fs::create_dir_all(&d);
    if let Ok(s) = serde_json::to_string_pretty(c) {
        let _ = fs::write(d.join("config.json"), s);
    }
}

/// Báo tiến độ cho UI.
#[derive(Default)]
pub struct Progress {
    pub status: Mutex<String>,
    pub frac: Mutex<f32>,
}
impl Progress {
    pub fn set(&self, frac: f32, msg: impl Into<String>) {
        *self.status.lock().unwrap() = msg.into();
        *self.frac.lock().unwrap() = frac;
    }
}

// ---------------------------------------------------------------- HTTP

pub fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .user_agent("lite-launcher/0.1")
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .build()
}

fn get_json(a: &ureq::Agent, url: &str) -> Res<Value> {
    a.get(url)
        .call()
        .map_err(|x| format!("{url}: {x}"))?
        .into_json::<Value>()
        .map_err(e)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Tải file (ghi .part rồi đổi tên). Có `sha1` thì kiểm tra lại sau khi tải.
fn download(a: &ureq::Agent, url: &str, dest: &Path, sha1: Option<&str>) -> Res<()> {
    if dest.exists() {
        return Ok(());
    }
    if let Some(p) = dest.parent() {
        fs::create_dir_all(p).map_err(e)?;
    }
    let part = dest.with_extension("part");
    let mut last = String::new();
    for _ in 0..3 {
        let r = (|| -> Res<()> {
            let resp = a.get(url).call().map_err(|x| format!("{url}: {x}"))?;
            let mut rd = resp.into_reader();
            let mut f = fs::File::create(&part).map_err(e)?;
            let mut h = Sha1::new();
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = rd.read(&mut buf).map_err(e)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                f.write_all(&buf[..n]).map_err(e)?;
            }
            drop(f);
            if let Some(want) = sha1 {
                let got = hex(&h.finalize());
                if !got.eq_ignore_ascii_case(want) {
                    return Err(format!("sai sha1 {url}"));
                }
            }
            fs::rename(&part, dest).map_err(e)
        })();
        match r {
            Ok(()) => return Ok(()),
            Err(x) => last = x,
        }
    }
    let _ = fs::remove_file(&part);
    Err(last)
}

struct Job {
    url: String,
    dest: PathBuf,
    sha1: Option<String>,
}

/// Tải song song nhiều file.
fn download_all(a: &ureq::Agent, jobs: Vec<Job>, p: &Progress, label: &str, lo: f32, hi: f32) -> Res<()> {
    let jobs: Vec<Job> = jobs.into_iter().filter(|j| !j.dest.exists()).collect();
    if jobs.is_empty() {
        return Ok(());
    }
    let total = jobs.len();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let err: Mutex<Option<String>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..12.min(total) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= total || err.lock().unwrap().is_some() {
                    break;
                }
                let j = &jobs[i];
                if let Err(x) = download(a, &j.url, &j.dest, j.sha1.as_deref()) {
                    *err.lock().unwrap() = Some(x);
                    break;
                }
                let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                p.set(lo + (hi - lo) * d as f32 / total as f32, format!("{label} {d}/{total}"));
            });
        }
    });
    match err.into_inner().unwrap() {
        Some(x) => Err(x),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------- Rules / args

pub fn rules_ok(rules: Option<&Value>, features: &HashSet<&str>) -> bool {
    let Some(arr) = rules.and_then(|r| r.as_array()) else {
        return true;
    };
    let mut allowed = false;
    for r in arr {
        let action = r["action"].as_str() == Some("allow");
        let mut m = true;
        if let Some(os) = r.get("os") {
            if let Some(n) = os["name"].as_str() {
                if n != "windows" {
                    m = false;
                }
            }
            if let Some(ar) = os["arch"].as_str() {
                if ar != "x86_64" && ar != "amd64" {
                    m = false;
                }
            }
        }
        if let Some(f) = r.get("features").and_then(|f| f.as_object()) {
            for (k, v) in f {
                if v.as_bool().unwrap_or(false) != features.contains(k.as_str()) {
                    m = false;
                }
            }
        }
        if m {
            allowed = action;
        }
    }
    allowed
}

pub fn collect_args(v: Option<&Value>, features: &HashSet<&str>) -> Vec<String> {
    let mut out = vec![];
    let Some(arr) = v.and_then(|v| v.as_array()) else {
        return out;
    };
    for it in arr {
        match it {
            Value::String(s) => out.push(s.clone()),
            Value::Object(_) => {
                if rules_ok(it.get("rules"), features) {
                    match &it["value"] {
                        Value::String(s) => out.push(s.clone()),
                        Value::Array(a) => out.extend(a.iter().filter_map(|x| x.as_str().map(String::from))),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out
}

pub fn substitute(s: &str, vars: &HashMap<&str, String>) -> String {
    let mut out = s.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("${{{k}}}"), v);
    }
    out
}

/// UUID offline giống server vanilla: UUID v3 của "OfflinePlayer:<tên>".
pub fn offline_uuid(name: &str) -> String {
    let mut d = md5::compute(format!("OfflinePlayer:{name}").as_bytes()).0;
    d[6] = (d[6] & 0x0f) | 0x30;
    d[8] = (d[8] & 0x3f) | 0x80;
    let h = hex(&d);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

pub fn maven_path(name: &str) -> Option<String> {
    let name = name.split('@').next()?;
    let p: Vec<&str> = name.split(':').collect();
    if p.len() < 3 {
        return None;
    }
    let (g, a, v) = (p[0].replace('.', "/"), p[1], p[2]);
    let cls = if p.len() > 3 { format!("-{}", p[3]) } else { String::new() };
    Some(format!("{g}/{a}/{v}/{a}-{v}{cls}.jar"))
}

// ---------------------------------------------------------------- Chuẩn bị

pub struct Dirs {
    pub root: PathBuf,
    pub libs: PathBuf,
    pub assets: PathBuf,
    pub versions: PathBuf,
    pub runtime: PathBuf,
    pub instance: PathBuf,
}

impl Dirs {
    pub fn new(mc: &str) -> Dirs {
        let root = data_dir();
        Dirs {
            libs: root.join("libraries"),
            assets: root.join("assets"),
            versions: root.join("versions"),
            runtime: root.join("runtime"),
            instance: root.join("instances").join(format!("{mc}-fabric")),
            root,
        }
    }
}

fn vanilla_json(a: &ureq::Agent, d: &Dirs, mc: &str) -> Res<Value> {
    let f = d.versions.join(mc).join(format!("{mc}.json"));
    if let Ok(s) = fs::read_to_string(&f) {
        if let Ok(v) = serde_json::from_str(&s) {
            return Ok(v);
        }
    }
    let man = get_json(a, MANIFEST_URL)?;
    let url = man["versions"]
        .as_array()
        .and_then(|v| v.iter().find(|x| x["id"].as_str() == Some(mc)))
        .and_then(|x| x["url"].as_str())
        .ok_or_else(|| format!("Không tìm thấy Minecraft {mc} trong danh sách Mojang"))?
        .to_string();
    let v = get_json(a, &url)?;
    fs::create_dir_all(f.parent().unwrap()).map_err(e)?;
    fs::write(&f, serde_json::to_string(&v).map_err(e)?).map_err(e)?;
    Ok(v)
}

fn fabric_profile(a: &ureq::Agent, d: &Dirs, mc: &str, update: bool) -> Res<Value> {
    let f = d.instance.join("fabric_profile.json");
    if !update {
        if let Ok(s) = fs::read_to_string(&f) {
            if let Ok(v) = serde_json::from_str(&s) {
                return Ok(v);
            }
        }
    }
    let list = get_json(a, &format!("https://meta.fabricmc.net/v2/versions/loader/{mc}"))?;
    let arr = list.as_array().ok_or("Fabric trả dữ liệu lạ")?;
    let pick = arr
        .iter()
        .find(|x| x["loader"]["stable"].as_bool() == Some(true))
        .or(arr.first())
        .ok_or_else(|| format!("Fabric chưa hỗ trợ Minecraft {mc}"))?;
    let lv = pick["loader"]["version"].as_str().ok_or("thiếu version loader")?;
    let prof = get_json(a, &format!("https://meta.fabricmc.net/v2/versions/loader/{mc}/{lv}/profile/json"))?;
    fs::create_dir_all(&d.instance).map_err(e)?;
    fs::write(&f, serde_json::to_string(&prof).map_err(e)?).map_err(e)?;
    Ok(prof)
}

fn ensure_java(a: &ureq::Agent, d: &Dirs, major: u32, p: &Progress) -> Res<PathBuf> {
    let home = d.runtime.join(format!("java{major}"));
    if let Some(j) = find_java(&home) {
        return Ok(j);
    }
    p.set(0.05, format!("Tải Java {major} (chỉ lần đầu)..."));
    fs::create_dir_all(&d.runtime).map_err(e)?;
    let zip = d.runtime.join(format!("jre{major}.zip"));
    let url = format!(
        "https://api.adoptium.net/v3/binary/latest/{major}/ga/windows/x64/jre/hotspot/normal/eclipse"
    );
    let _ = fs::remove_file(&zip);
    download(a, &url, &zip, None)?;
    p.set(0.1, "Giải nén Java...");
    let f = fs::File::open(&zip).map_err(e)?;
    let mut z = zip::ZipArchive::new(f).map_err(e)?;
    let _ = fs::remove_dir_all(&home);
    z.extract(&home).map_err(e)?;
    let _ = fs::remove_file(&zip);
    find_java(&home).ok_or_else(|| "Giải nén Java xong nhưng không thấy java.exe".into())
}

fn find_java(home: &Path) -> Option<PathBuf> {
    let exe = if cfg!(windows) { "java.exe" } else { "java" };
    let direct = home.join("bin").join(exe);
    if direct.exists() {
        return Some(direct);
    }
    for en in fs::read_dir(home).ok()?.flatten() {
        let c = en.path().join("bin").join(exe);
        if c.exists() {
            return Some(c);
        }
    }
    None
}

#[derive(Serialize, Deserialize, Default)]
struct ModState(HashMap<String, String>); // project_id -> tên file đang cài

fn install_mod(
    a: &ureq::Agent,
    id: &str,
    mc: &str,
    dir: &Path,
    state: &mut ModState,
    seen: &mut HashSet<String>,
    notes: &mut Vec<String>,
) {
    if !seen.insert(id.to_string()) {
        return;
    }
    let url = format!(
        "https://api.modrinth.com/v2/project/{id}/version?loaders=%5B%22fabric%22%5D&game_versions=%5B%22{mc}%22%5D"
    );
    let vers = match get_json(a, &url) {
        Ok(v) => v,
        Err(x) => {
            notes.push(format!("Bỏ qua {id}: {x}"));
            return;
        }
    };
    let Some(arr) = vers.as_array() else { return };
    let Some(v) = arr
        .iter()
        .find(|v| v["version_type"].as_str() == Some("release"))
        .or(arr.first())
    else {
        notes.push(format!("Bỏ qua {id}: chưa có bản cho Minecraft {mc}"));
        return;
    };
    let files = v["files"].as_array();
    let Some(f) = files.and_then(|fs| fs.iter().find(|f| f["primary"].as_bool() == Some(true)).or(fs.first())) else {
        return;
    };
    let (Some(fname), Some(furl)) = (f["filename"].as_str(), f["url"].as_str()) else { return };
    let project_id = v["project_id"].as_str().unwrap_or(id).to_string();
    if let Some(old) = state.0.get(&project_id) {
        if old != fname {
            let _ = fs::remove_file(dir.join(old));
        }
    }
    if let Err(x) = download(a, furl, &dir.join(fname), f["hashes"]["sha1"].as_str()) {
        notes.push(format!("Lỗi tải {fname}: {x}"));
        return;
    }
    state.0.insert(project_id, fname.to_string());
    if let Some(deps) = v["dependencies"].as_array() {
        for dep in deps {
            if dep["dependency_type"].as_str() == Some("required") {
                if let Some(pid) = dep["project_id"].as_str() {
                    install_mod(a, pid, mc, dir, state, seen, notes);
                }
            }
        }
    }
}

fn install_fps_mods(a: &ureq::Agent, d: &Dirs, mc: &str, p: &Progress) -> Vec<String> {
    let dir = d.instance.join("mods");
    let _ = fs::create_dir_all(&dir);
    let sf = d.instance.join("mods_managed.json");
    let mut state: ModState = fs::read_to_string(&sf)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let mut notes = vec![];
    let mut seen = HashSet::new();
    for (i, slug) in FPS_MODS.iter().enumerate() {
        p.set(0.3 + 0.1 * i as f32 / FPS_MODS.len() as f32, format!("Cài mod {slug}..."));
        install_mod(a, slug, mc, &dir, &mut state, &mut seen, &mut notes);
    }
    let _ = fs::write(&sf, serde_json::to_string(&state).unwrap_or_default());
    notes
}

/// Cờ JVM. G1 mặc định (ít tốn RAM hơn); ZGC tuỳ chọn (ổn định khung hình hơn, tốn RAM hơn).
pub fn jvm_flags(c: &Config, cds: &Path) -> Vec<String> {
    let mut v: Vec<String> = vec![
        format!("-Xms{}M", 1024.min(c.ram_mb)),
        format!("-Xmx{}M", c.ram_mb),
    ];
    if c.use_zgc {
        v.push("-XX:+UseZGC".into());
    } else {
        for f in [
            "-XX:+UseG1GC",
            "-XX:MaxGCPauseMillis=50",
            "-XX:G1NewSizePercent=30",
            "-XX:G1MaxNewSizePercent=40",
            "-XX:G1HeapRegionSize=16M",
            "-XX:G1ReservePercent=20",
            "-XX:InitiatingHeapOccupancyPercent=15",
            "-XX:SurvivorRatio=32",
            "-XX:MaxTenuringThreshold=1",
        ] {
            v.push(f.into());
        }
    }
    v.push("-XX:+PerfDisableSharedMem".into());
    // CDS động: lần chạy đầu tạo cache lớp, các lần sau nạp game nhanh hơn rõ rệt.
    v.push("-XX:+AutoCreateSharedArchive".into());
    v.push(format!("-XX:SharedArchiveFile={}", cds.display()));
    v
}

#[cfg(windows)]
fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000);
}
#[cfg(not(windows))]
fn no_window(_: &mut Command) {}

/// Bắt Windows dùng card rời (RTX) cho java.exe — laptop hybrid hay chạy nhầm card onboard.
fn prefer_dgpu(exe: &Path) {
    #[cfg(windows)]
    {
        let mut c = Command::new("reg");
        c.args([
            "add",
            r"HKCU\Software\Microsoft\DirectX\UserGpuPreferences",
            "/v",
            &exe.display().to_string(),
            "/t",
            "REG_SZ",
            "/d",
            "GpuPreference=2;",
            "/f",
        ]);
        no_window(&mut c);
        let _ = c.stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    #[cfg(not(windows))]
    let _ = exe;
}

pub struct Prepared {
    pub cmd: Command,
    pub log: PathBuf,
    pub notes: Vec<String>,
}

/// Tải đủ mọi thứ còn thiếu rồi dựng lệnh chạy. `update`: ép kiểm tra lại Fabric + mod trên mạng.
pub fn prepare(cfg: &Config, update: bool, p: &Progress) -> Res<Prepared> {
    let mc = cfg.version.trim();
    let d = Dirs::new(mc);
    let a = agent();
    fs::create_dir_all(&d.instance).map_err(e)?;

    p.set(0.02, "Đọc thông tin phiên bản...");
    let van = vanilla_json(&a, &d, mc)?;
    let prof = fabric_profile(&a, &d, mc, update)?;

    let major = van["javaVersion"]["majorVersion"].as_u64().unwrap_or(25) as u32;
    let java = ensure_java(&a, &d, major, p)?;

    let mut feats: HashSet<&str> = HashSet::new();
    if !cfg.server.trim().is_empty() {
        feats.insert("is_quick_play_multiplayer");
    }

    // Client jar
    p.set(0.12, "Kiểm tra client...");
    let client = d.versions.join(mc).join(format!("{mc}.jar"));
    let c = &van["downloads"]["client"];
    if let (Some(u), true) = (c["url"].as_str(), !client.exists()) {
        p.set(0.12, "Tải client Minecraft...");
        download(&a, u, &client, c["sha1"].as_str())?;
    }

    // Libraries (vanilla + Fabric)
    let mut jobs = vec![];
    let mut cp: Vec<PathBuf> = vec![];
    let mut seen = HashSet::new();
    for lib in van["libraries"].as_array().into_iter().flatten() {
        if !rules_ok(lib.get("rules"), &feats) {
            continue;
        }
        let art = &lib["downloads"]["artifact"];
        let (Some(path), Some(url)) = (art["path"].as_str(), art["url"].as_str()) else {
            continue;
        };
        let dest = d.libs.join(path);
        if seen.insert(path.to_string()) {
            cp.push(dest.clone());
            jobs.push(Job { url: url.into(), dest, sha1: art["sha1"].as_str().map(String::from) });
        }
    }
    for lib in prof["libraries"].as_array().into_iter().flatten() {
        let (Some(name), Some(base)) = (lib["name"].as_str(), lib["url"].as_str()) else {
            continue;
        };
        let Some(path) = maven_path(name) else { continue };
        let dest = d.libs.join(&path);
        if seen.insert(path.clone()) {
            cp.push(dest.clone());
            jobs.push(Job { url: format!("{}{}", base, path), dest, sha1: lib["sha1"].as_str().map(String::from) });
        }
    }
    download_all(&a, jobs, p, "Tải thư viện", 0.15, 0.25)?;
    cp.push(client);

    // Assets
    let ai = &van["assetIndex"];
    let ai_id = ai["id"].as_str().ok_or("thiếu assetIndex")?.to_string();
    let idx_path = d.assets.join("indexes").join(format!("{ai_id}.json"));
    if !idx_path.exists() {
        p.set(0.26, "Tải danh mục tài nguyên...");
        download(&a, ai["url"].as_str().ok_or("thiếu url assetIndex")?, &idx_path, ai["sha1"].as_str())?;
    }
    let idx: Value = serde_json::from_str(&fs::read_to_string(&idx_path).map_err(e)?).map_err(e)?;
    let mut jobs = vec![];
    for (_, o) in idx["objects"].as_object().into_iter().flatten() {
        if let Some(h) = o["hash"].as_str() {
            let pre = &h[..2];
            jobs.push(Job {
                url: format!("https://resources.download.minecraft.net/{pre}/{h}"),
                dest: d.assets.join("objects").join(pre).join(h),
                sha1: Some(h.to_string()),
            });
        }
    }
    download_all(&a, jobs, p, "Tải tài nguyên", 0.27, 0.6)?;

    // Mod
    let mut notes = vec![];
    let mods_dir = d.instance.join("mods");
    let _ = fs::create_dir_all(&mods_dir);
    let have_mods = fs::read_dir(&mods_dir).map(|r| r.count() > 0).unwrap_or(false);
    if cfg.fps_mods && (update || !have_mods) {
        notes = install_fps_mods(&a, &d, mc, p);
    }

    // Dựng lệnh
    p.set(0.95, "Khởi động game...");
    let natives = d.instance.join("natives");
    let _ = fs::create_dir_all(&natives);
    let sep = if cfg!(windows) { ";" } else { ":" };
    let classpath = cp.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(sep);
    let uuid = offline_uuid(&cfg.name);
    let mut vars: HashMap<&str, String> = HashMap::new();
    for (k, v) in [
        ("auth_player_name", cfg.name.clone()),
        ("version_name", mc.to_string()),
        ("game_directory", d.instance.display().to_string()),
        ("assets_root", d.assets.display().to_string()),
        ("assets_index_name", ai_id),
        ("auth_uuid", uuid),
        ("auth_access_token", "0".into()),
        ("auth_xuid", "0".into()),
        ("clientid", "0".into()),
        ("user_type", "legacy".into()),
        ("version_type", "release".into()),
        ("natives_directory", natives.display().to_string()),
        ("launcher_name", "lite-launcher".into()),
        ("launcher_version", "0.1".into()),
        ("classpath", classpath.clone()),
        ("library_directory", d.libs.display().to_string()),
        ("classpath_separator", sep.to_string()),
        ("quickPlayMultiplayer", cfg.server.trim().to_string()),
        ("user_properties", "{}".into()),
    ] {
        vars.insert(k, v);
    }

    let cds = d.instance.join("game.jsa");
    let mut args: Vec<String> = jvm_flags(cfg, &cds);
    let mut jvm = collect_args(van["arguments"].get("jvm"), &feats);
    jvm.extend(collect_args(prof["arguments"].get("jvm"), &feats));
    if !jvm.iter().any(|x| x == "-cp" || x == "-classpath") {
        jvm.push("-cp".into());
        jvm.push("${classpath}".into());
    }
    args.extend(jvm.iter().map(|s| substitute(s, &vars)));
    let main = prof["mainClass"]
        .as_str()
        .or(van["mainClass"].as_str())
        .ok_or("thiếu mainClass")?;
    args.push(main.to_string());
    let mut game = collect_args(van["arguments"].get("game"), &feats);
    game.extend(collect_args(prof["arguments"].get("game"), &feats));
    args.extend(game.iter().map(|s| substitute(s, &vars)));

    if cfg.force_dgpu {
        prefer_dgpu(&java);
    }

    let log = d.instance.join("launcher_last.log");
    let lf = fs::File::create(&log).map_err(e)?;
    let lf2 = lf.try_clone().map_err(e)?;
    let mut cmd = Command::new(&java);
    cmd.args(&args).current_dir(&d.instance).stdout(lf).stderr(lf2);
    no_window(&mut cmd);
    Ok(Prepared { cmd, log, notes })
}

/// Chạy game. Trả về Ok(None) nếu game vẫn sống sau vài giây (coi như khởi động ổn).
pub fn launch(mut cmd: Command, wait_secs: u64) -> Res<(Child, Option<i32>)> {
    let mut child = cmd.spawn().map_err(|x| format!("Không chạy được Java: {x}"))?;
    for _ in 0..wait_secs * 4 {
        std::thread::sleep(Duration::from_millis(250));
        if let Ok(Some(st)) = child.try_wait() {
            return Ok((child, Some(st.code().unwrap_or(-1))));
        }
    }
    Ok((child, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn uuid_offline_known() {
        assert_eq!(offline_uuid("Notch"), "b50ad385-829d-3141-a216-7e7d7539ba7f");
    }

    #[test]
    fn maven() {
        assert_eq!(
            maven_path("net.fabricmc:fabric-loader:0.19.5").unwrap(),
            "net/fabricmc/fabric-loader/0.19.5/fabric-loader-0.19.5.jar"
        );
        assert_eq!(
            maven_path("org.ow2.asm:asm:9.8").unwrap(),
            "org/ow2/asm/asm/9.8/asm-9.8.jar"
        );
    }

    #[test]
    fn rules() {
        let f: HashSet<&str> = HashSet::new();
        let win = json!([{"action":"allow","os":{"name":"windows"}}]);
        let osx = json!([{"action":"allow","os":{"name":"osx"}}]);
        let x86 = json!([{"action":"allow","os":{"name":"windows","arch":"x86"}}]);
        let notosx = json!([{"action":"allow"},{"action":"disallow","os":{"name":"osx"}}]);
        assert!(rules_ok(Some(&win), &f));
        assert!(!rules_ok(Some(&osx), &f));
        assert!(!rules_ok(Some(&x86), &f));
        assert!(rules_ok(Some(&notosx), &f));
        assert!(rules_ok(None, &f));
        let demo = json!([{"action":"allow","features":{"is_demo_user":true}}]);
        assert!(!rules_ok(Some(&demo), &f));
        let qp = json!([{"action":"allow","features":{"is_quick_play_multiplayer":true}}]);
        let mut f2 = HashSet::new();
        f2.insert("is_quick_play_multiplayer");
        assert!(rules_ok(Some(&qp), &f2));
        assert!(!rules_ok(Some(&qp), &f));
    }

    #[test]
    fn args_substitute() {
        let v = json!([
            "--username", "${auth_player_name}",
            {"rules":[{"action":"allow","features":{"is_quick_play_multiplayer":true}}],
             "value":["--quickPlayMultiplayer","${quickPlayMultiplayer}"]},
            {"rules":[{"action":"allow","os":{"name":"osx"}}],"value":"-XstartOnFirstThread"}
        ]);
        let mut f = HashSet::new();
        f.insert("is_quick_play_multiplayer");
        let out = collect_args(Some(&v), &f);
        let mut vars = HashMap::new();
        vars.insert("auth_player_name", "An".to_string());
        vars.insert("quickPlayMultiplayer", "26.1.0.5:25565".to_string());
        let out: Vec<String> = out.iter().map(|s| substitute(s, &vars)).collect();
        assert_eq!(out, ["--username", "An", "--quickPlayMultiplayer", "26.1.0.5:25565"]);
    }

    #[test]
    fn flags() {
        let c = Config { ram_mb: 4096, ..Default::default() };
        let f = jvm_flags(&c, Path::new("x.jsa"));
        assert!(f.contains(&"-Xmx4096M".to_string()));
        assert!(f.contains(&"-XX:+UseG1GC".to_string()));
        let z = Config { use_zgc: true, ..c };
        assert!(jvm_flags(&z, Path::new("x.jsa")).contains(&"-XX:+UseZGC".to_string()));
    }
}
