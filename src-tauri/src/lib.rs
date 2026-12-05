use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::Emitter;

const MANIFEST_URL: &str = "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json";
const ASSETS_URL: &str = "https://resources.download.minecraft.net";
const LIBS_URL: &str = "https://libraries.minecraft.net/";
const MODRINTH: &str = "https://api.modrinth.com/v2";
const FORGE_PROMOS_URL: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json";
static SETTINGS_LOCK: Mutex<()> = Mutex::new(());

type Http = reqwest::blocking::Client;
static HTTP_CLIENT: OnceLock<Http> = OnceLock::new();
static JAVA_VERSIONS: Mutex<Option<(Instant, Vec<(u32, String)>)>> = Mutex::new(None);

#[derive(Clone, Serialize, Deserialize)]
pub struct BuildConfig {
    pub name: String,
    pub version: String,
    #[serde(deserialize_with = "deserialize_loader")]
    pub loader: String,
    #[serde(default)]
    pub loader_version: Option<String>,
    #[serde(default)]
    pub cover_image: Option<String>,
    #[serde(default = "default_cover_position")]
    pub cover_position_x: u8,
    #[serde(default = "default_cover_position")]
    pub cover_position_y: u8,
    #[serde(default = "default_cover_zoom")]
    pub cover_zoom: u8,
    pub ram_mb: u32,
    #[serde(default)]
    pub playtime_secs: u64,
}

fn deserialize_loader<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let loader = String::deserialize(deserializer)?;
    Ok(match loader.as_str() {
        "Ванильная" | "Ванільна" => "Vanilla".into(),
        _ => loader,
    })
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherSettings {
    pub username: String,
    #[serde(default = "default_game_directory")]
    pub game_directory: String,
    #[serde(default = "empty_accounts")]
    pub accounts: Vec<String>,
    #[serde(default)]
    pub selected_account: usize,
    pub java_path: String,
    #[serde(default)]
    pub jvm_args: String,
    pub default_ram_mb: u32,
    pub window_width: u32,
    pub window_height: u32,
    pub fullscreen: bool,
    #[serde(default)]
    pub close_on_launch: bool,
    #[serde(default)]
    pub disable_animations: bool,
    pub spark_particles: bool,
    pub theme: String,
    pub language: String,
    #[serde(default = "default_log_limit")]
    pub log_limit: usize,
    pub builds: Vec<BuildConfig>,
    pub selected: usize,
}

fn normalize_theme(theme: &str) -> String {
    if theme == "light" {
        "light".into()
    } else {
        "dark".into()
    }
}

fn default_log_limit() -> usize {
    3000
}

fn default_cover_position() -> u8 {
    50
}

fn default_cover_zoom() -> u8 {
    100
}

fn empty_accounts() -> Vec<String> {
    Vec::new()
}

fn default_game_root() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ember-launcher")
}

fn default_game_directory() -> String {
    default_game_root().to_string_lossy().into_owned()
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            username: "whyka".into(),
            game_directory: default_game_directory(),
            accounts: vec!["whyka".into()],
            selected_account: 0,
            java_path: "auto".into(),
            jvm_args: String::new(),
            default_ram_mb: 4096,
            window_width: 1280,
            window_height: 720,
            fullscreen: false,
            close_on_launch: false,
            disable_animations: false,
            spark_particles: true,
            theme: "dark".into(),
            language: "ru".into(),
            log_limit: default_log_limit(),
            builds: vec![BuildConfig {
                name: "Main".into(),
                version: "1.21.4".into(),
                loader: "Fabric".into(),
                loader_version: None,
                cover_image: None,
                cover_position_x: default_cover_position(),
                cover_position_y: default_cover_position(),
                cover_zoom: default_cover_zoom(),
                ram_mb: 4096,
                playtime_secs: 0,
            }],
            selected: 0,
        }
    }
}

impl LauncherSettings {
    fn normalize_accounts(&mut self) {
        let current_username = self.username.trim().to_string();
        let mut seen = HashSet::new();
        self.accounts = self
            .accounts
            .drain(..)
            .map(|account| account.trim().to_string())
            .filter(|account| !account.is_empty() && seen.insert(account.to_ascii_lowercase()))
            .collect();

        if self.accounts.is_empty() {
            self.accounts.push(if current_username.is_empty() {
                "whyka".into()
            } else {
                current_username.clone()
            });
        }

        if !current_username.is_empty()
            && !self
                .accounts
                .iter()
                .any(|account| account.eq_ignore_ascii_case(&current_username))
        {
            self.accounts.push(current_username);
            self.selected_account = self.accounts.len() - 1;
        } else {
            self.selected_account = self.selected_account.min(self.accounts.len() - 1);
        }
        self.username = self.accounts[self.selected_account].clone();
    }
}

struct Job {
    url: String,
    dest: PathBuf,
    sha1: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct InstalledItem {
    project_id: String,
    title: String,
    filename: String,
    dir: String,
}

#[derive(Serialize)]
struct MinecraftVersion {
    id: String,
    kind: String,
}

fn os_name() -> &'static str {
    if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "osx"
    }
}

fn rules_allow(rules: Option<&Value>) -> bool {
    let Some(rules) = rules.and_then(|r| r.as_array()) else {
        return true;
    };
    let mut allow = false;
    for r in rules {
        let mut ok = r.get("features").is_none();
        if let Some(os) = r.get("os") {
            if let Some(n) = os.get("name").and_then(|n| n.as_str()) {
                if n != os_name() {
                    ok = false;
                }
            }
            if let Some(a) = os.get("arch").and_then(|a| a.as_str()) {
                let m = match a {
                    "arm64" => cfg!(target_arch = "aarch64"),
                    "x86" => cfg!(target_arch = "x86"),
                    _ => true,
                };
                if !m {
                    ok = false;
                }
            }
        }
        if ok {
            allow = r.get("action").and_then(|a| a.as_str()) == Some("allow");
        }
    }
    allow
}

fn subst(s: &str, vars: &HashMap<&'static str, String>) -> String {
    let mut out = s.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("${{{k}}}"), v);
    }
    out
}

fn collect_args(v: Option<&Value>, vars: &HashMap<&'static str, String>) -> Vec<String> {
    let mut out = Vec::new();
    let Some(arr) = v.and_then(|v| v.as_array()) else {
        return out;
    };
    for item in arr {
        match item {
            Value::String(s) => out.push(subst(s, vars)),
            Value::Object(_) => {
                if !rules_allow(item.get("rules")) {
                    continue;
                }
                match item.get("value") {
                    Some(Value::String(s)) => out.push(subst(s, vars)),
                    Some(Value::Array(a)) => {
                        for x in a {
                            if let Some(s) = x.as_str() {
                                out.push(subst(s, vars));
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out
}

fn parse_jvm_arguments(input: &str) -> Result<Vec<String>> {
    let mut args = Vec::new();
    let mut arg = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.peek().copied() {
                let escaped = next == '\\'
                    || quote == Some(next)
                    || (quote.is_none() && (next == '"' || next == '\'' || next.is_whitespace()));
                if escaped {
                    chars.next();
                    arg.push(next);
                } else {
                    arg.push(ch);
                }
            } else {
                arg.push(ch);
            }
            started = true;
            continue;
        }

        if let Some(active_quote) = quote {
            if ch == active_quote {
                quote = None;
            } else {
                arg.push(ch);
            }
            started = true;
            continue;
        }

        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                started = true;
            }
            ch if ch.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut arg));
                    started = false;
                }
            }
            _ => {
                arg.push(ch);
                started = true;
            }
        }
    }

    if quote.is_some() {
        bail!("Unclosed quote in JVM arguments");
    }
    if started {
        args.push(arg);
    }
    Ok(args)
}

fn http() -> Result<Http> {
    if let Some(client) = HTTP_CLIENT.get() {
        return Ok(client.clone());
    }

    let client = reqwest::blocking::Client::builder()
        .user_agent("EmberLauncher/0.2")
        .timeout(Duration::from_secs(300))
        .build()?;
    let _ = HTTP_CLIENT.set(client.clone());
    Ok(HTTP_CLIENT.get().cloned().unwrap_or(client))
}

fn minecraft_username_is_valid(username: &str) -> bool {
    (3..=16).contains(&username.len())
        && username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn skin_texture_url(profile: &Value) -> Result<Option<(String, bool)>> {
    let Some(value) = profile["properties"]
        .as_array()
        .and_then(|properties| {
            properties
                .iter()
                .find(|property| property["name"].as_str() == Some("textures"))
        })
        .and_then(|property| property["value"].as_str())
    else {
        return Ok(None);
    };

    let decoded = BASE64
        .decode(value)
        .context("Invalid Minecraft texture data")?;
    let textures: Value =
        serde_json::from_slice(&decoded).context("Invalid Minecraft texture profile")?;
    let Some(raw_url) = textures["textures"]["SKIN"]["url"].as_str() else {
        return Ok(None);
    };
    let mut url = reqwest::Url::parse(raw_url).context("Invalid Minecraft skin URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str() != Some("textures.minecraft.net")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("Minecraft profile returned an unsupported skin URL");
    }
    if url.scheme() == "http" {
        url.set_scheme("https")
            .map_err(|_| anyhow::anyhow!("Could not secure Minecraft skin URL"))?;
    }
    let slim = textures["textures"]["SKIN"]["metadata"]["model"].as_str() == Some("slim");
    Ok(Some((url.to_string(), slim)))
}

#[derive(Serialize)]
struct PlayerSkin {
    texture_data: String,
    slim: bool,
}

fn fetch_player_skin(username: &str) -> Result<Option<PlayerSkin>> {
    if !minecraft_username_is_valid(username) {
        return Ok(None);
    }

    let client = http()?;
    let lookup = client
        .get(format!(
            "https://api.mojang.com/users/profiles/minecraft/{username}"
        ))
        .timeout(Duration::from_secs(8))
        .send()?;
    if matches!(
        lookup.status(),
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::NO_CONTENT
    ) {
        return Ok(None);
    }
    let profile: Value = lookup.error_for_status()?.json()?;
    let id = profile["id"]
        .as_str()
        .context("Minecraft profile did not include an ID")?;
    if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("Minecraft profile returned an invalid ID");
    }

    let profile: Value = client
        .get(format!(
            "https://sessionserver.mojang.com/session/minecraft/profile/{id}"
        ))
        .timeout(Duration::from_secs(8))
        .send()?
        .error_for_status()?
        .json()?;
    let Some((texture_url, slim)) = skin_texture_url(&profile)? else {
        return Ok(None);
    };

    const MAX_SKIN_BYTES: u64 = 1_048_576;
    let response = client
        .get(texture_url)
        .timeout(Duration::from_secs(8))
        .send()?
        .error_for_status()?;
    if response
        .content_length()
        .is_some_and(|length| length > MAX_SKIN_BYTES)
    {
        bail!("Minecraft skin texture is too large");
    }
    if response.url().scheme() != "https"
        || response.url().host_str() != Some("textures.minecraft.net")
    {
        bail!("Minecraft skin texture redirected to an unsupported host");
    }
    let mut bytes = Vec::new();
    response.take(MAX_SKIN_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SKIN_BYTES || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        bail!("Minecraft skin texture is not a valid PNG");
    }
    Ok(Some(PlayerSkin {
        texture_data: format!("data:image/png;base64,{}", BASE64.encode(&bytes)),
        slim,
    }))
}

fn cache_java_versions(versions: &[(u32, String)]) {
    if let Ok(mut cache) = JAVA_VERSIONS.lock() {
        *cache = (!versions.is_empty()).then(|| (Instant::now(), versions.to_vec()));
    }
}

fn cached_javas() -> Vec<(u32, String)> {
    if let Ok(cache) = JAVA_VERSIONS.lock() {
        if let Some((cached_at, versions)) = cache.as_ref() {
            if cached_at.elapsed() < Duration::from_secs(30) {
                return versions.clone();
            }
        }
    }

    let versions = detect_javas();
    cache_java_versions(&versions);
    versions
}

fn java_for_version(required: u32) -> Result<String> {
    let mut versions = cached_javas();
    if !versions.is_empty() && !versions.iter().any(|(major, _)| *major >= required) {
        versions = detect_javas();
        cache_java_versions(&versions);
    }
    versions
        .into_iter()
        .find(|(major, _)| *major >= required)
        .map(|(_, path)| path)
        .context("Java not found")
}

fn sha1_ok(path: &Path, expected: &str) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    hex::encode(Sha1::digest(&bytes)).eq_ignore_ascii_case(expected)
}

fn fetch_file(client: &Http, url: &str, dest: &Path, sha1: Option<&str>) -> Result<()> {
    if dest.exists() {
        match sha1 {
            Some(h) if !sha1_ok(dest, h) => {}
            _ => return Ok(()),
        }
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = client.get(url).send()?.error_for_status()?.bytes()?;
    if let Some(h) = sha1 {
        if !hex::encode(Sha1::digest(&bytes)).eq_ignore_ascii_case(h) {
            bail!("sha1 mismatch for {url}");
        }
    }
    let tmp = dest.with_extension("part");
    fs::write(&tmp, &bytes)?;
    fs::rename(&tmp, dest)?;
    Ok(())
}

fn download_all(client: &Http, jobs: Vec<Job>, report: &dyn Fn(usize, usize)) -> Result<()> {
    let total = jobs.len();
    if total == 0 {
        report(0, 0);
        return Ok(());
    }
    let queue = Arc::new(Mutex::new(jobs));
    let done = Arc::new(AtomicUsize::new(0));
    let aborted = Arc::new(AtomicBool::new(false));
    let failed: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let mut handles = Vec::new();

    for _ in 0..total.min(8) {
        let queue = Arc::clone(&queue);
        let done = Arc::clone(&done);
        let aborted = Arc::clone(&aborted);
        let failed = Arc::clone(&failed);
        let client = client.clone();

        handles.push(thread::spawn(move || loop {
            if aborted.load(Ordering::Relaxed) {
                break;
            }
            let job = {
                let mut q = queue.lock().unwrap();
                q.pop()
            };
            let Some(j) = job else { break };
            if let Err(e) = fetch_file(&client, &j.url, &j.dest, j.sha1.as_deref()) {
                aborted.store(true, Ordering::Relaxed);
                let mut f = failed.lock().unwrap();
                if f.is_none() {
                    *f = Some(format!("{e:#}"));
                }
                break;
            }
            done.fetch_add(1, Ordering::Relaxed);
        }));
    }

    while !handles.iter().all(|h| h.is_finished()) {
        report(done.load(Ordering::Relaxed), total);
        thread::sleep(Duration::from_millis(100));
    }
    for h in handles {
        h.join()
            .map_err(|_| anyhow::anyhow!("A download worker panicked"))?;
    }
    if let Some(e) = failed.lock().unwrap().take() {
        bail!(e);
    }
    report(total, total);
    Ok(())
}

fn maven_path(name: &str) -> String {
    let mut p = name.split(':');
    let (g, a, v) = (
        p.next().unwrap_or(""),
        p.next().unwrap_or(""),
        p.next().unwrap_or(""),
    );
    format!("{}/{a}/{v}/{a}-{v}.jar", g.replace('.', "/"))
}

fn loader_profile(
    client: &Http,
    loader: &str,
    mc: &str,
    requested_version: Option<&str>,
    lib_dir: &Path,
) -> Result<(String, Vec<Job>)> {
    let meta = if loader == "Quilt" {
        "https://meta.quiltmc.org/v3/versions/loader"
    } else {
        "https://meta.fabricmc.net/v2/versions/loader"
    };
    let list: Value = client
        .get(format!("{meta}/{mc}"))
        .send()?
        .error_for_status()?
        .json()?;
    let lv = match requested_version {
        Some(version) => version.to_string(),
        None => list[0]["loader"]["version"]
            .as_str()
            .context("Loader version not found")?
            .to_string(),
    };
    let prof: Value = client
        .get(format!("{meta}/{mc}/{lv}/profile/json"))
        .send()?
        .error_for_status()?
        .json()?;
    let main = prof["mainClass"]
        .as_str()
        .context("Bad profile")?
        .to_string();
    let default_base = if loader == "Quilt" {
        "https://maven.quiltmc.org/repository/release/"
    } else {
        "https://maven.fabricmc.net/"
    };
    let mut jobs = Vec::new();
    for l in prof["libraries"].as_array().context("Bad profile")? {
        let Some(name) = l["name"].as_str() else {
            continue;
        };
        let mut base = l["url"].as_str().unwrap_or(default_base).to_string();
        if !base.ends_with('/') {
            base.push('/');
        }
        let path = maven_path(name);
        jobs.push(Job {
            url: format!("{base}{path}"),
            dest: lib_dir.join(&path),
            sha1: l["sha1"].as_str().map(String::from),
        });
    }
    Ok((main, jobs))
}

fn validate_loader_version(version: &str) -> Result<()> {
    if version.is_empty()
        || !version
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | '+'))
    {
        bail!("Invalid mod loader version: {version}");
    }
    Ok(())
}

fn latest_forge_version(client: &Http, mc: &str) -> Result<String> {
    let metadata: Value = client
        .get(FORGE_PROMOS_URL)
        .send()?
        .error_for_status()?
        .json()?;
    let promos = metadata["promos"]
        .as_object()
        .context("Invalid Forge promotions metadata")?;
    let version = promos
        .get(&format!("{mc}-recommended"))
        .or_else(|| promos.get(&format!("{mc}-latest")))
        .and_then(Value::as_str)
        .with_context(|| format!("Forge does not support Minecraft {mc}"))?;
    Ok(version.to_string())
}

fn forge_installer_url(mc: &str, version: &str) -> Result<String> {
    validate_loader_version(version)?;
    let artifact_version = format!("{mc}-{version}");
    Ok(format!(
        "https://maven.minecraftforge.net/net/minecraftforge/forge/{artifact_version}/forge-{artifact_version}-installer.jar"
    ))
}

fn find_installed_forge_profile(
    root: &Path,
    mc: &str,
    loader_version: &str,
) -> Result<Option<Value>> {
    let versions_dir = root.join("versions");
    if !versions_dir.exists() {
        return Ok(None);
    }
    for entry in fs::read_dir(versions_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        let lower_id = id.to_ascii_lowercase();
        if !lower_id.contains("forge")
            || lower_id.contains("neoforge")
            || !id.contains(loader_version)
        {
            continue;
        }
        let profile_path = entry.path().join(format!("{id}.json"));
        if !profile_path.is_file() {
            continue;
        }
        let profile: Value = serde_json::from_slice(&fs::read(profile_path)?)?;
        if profile["inheritsFrom"].as_str() == Some(mc) {
            return Ok(Some(profile));
        }
    }
    Ok(None)
}

fn run_forge_installer(java: &str, installer: &Path, root: &Path) -> Result<()> {
    let output = Command::new(java)
        .arg("-jar")
        .arg(installer)
        .arg("--installClient")
        .arg(root)
        .output()
        .context("Failed to start the Forge installer")?;
    if !output.status.success() {
        bail!(
            "Forge installer failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

fn ensure_minecraft_launcher_profile(root: &Path, mc: &str) -> Result<()> {
    let profile_path = root.join("launcher_profiles.json");
    if profile_path.exists() {
        return Ok(());
    }

    let profiles = serde_json::json!({
        "profiles": {
            "ember-launcher": {
                "name": "Ember Launcher",
                "type": "custom",
                "lastVersionId": mc,
                "gameDir": root.to_string_lossy()
            }
        },
        "settings": {},
        "version": 3
    });
    let content = serde_json::to_vec_pretty(&profiles)?;
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&profile_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Failed to create {}", profile_path.display()))
        }
    };
    file.write_all(&content)
        .with_context(|| format!("Failed to write {}", profile_path.display()))?;
    Ok(())
}

fn install_forge_family(
    client: &Http,
    java: &str,
    root: &Path,
    mc: &str,
    requested_version: Option<&str>,
    report: &dyn Fn(&str),
) -> Result<Value> {
    let version = match requested_version {
        Some(version) => version.to_string(),
        None => latest_forge_version(client, mc)?,
    };
    validate_loader_version(&version)?;
    if let Some(profile) = find_installed_forge_profile(root, mc, &version)? {
        return Ok(profile);
    }

    let url = forge_installer_url(mc, &version)?;
    let installer_dir = root.join("installers");
    fs::create_dir_all(&installer_dir)?;
    let installer_path = installer_dir.join(format!("Forge-{mc}-{version}-installer.jar"));
    report(&format!("Downloading Forge {version} installer..."));
    fetch_file(client, &url, &installer_path, None)?;

    report(&format!("Installing Forge {version}..."));
    ensure_minecraft_launcher_profile(root, mc)?;
    run_forge_installer(java, &installer_path, root)?;
    find_installed_forge_profile(root, mc, &version)?
        .with_context(|| format!("Forge installer completed but did not create a launch profile"))
}

fn merge_loader_profile(base: &mut Value, profile: &Value) -> Result<()> {
    if let Some(main_class) = profile["mainClass"].as_str() {
        base["mainClass"] = Value::String(main_class.to_string());
    }

    let base_libraries = base["libraries"]
        .as_array_mut()
        .context("Minecraft version metadata has no libraries array")?;
    if let Some(libraries) = profile["libraries"].as_array() {
        base_libraries.extend(libraries.iter().cloned());
    }

    for key in ["game", "jvm"] {
        let Some(arguments) = profile["arguments"][key].as_array() else {
            continue;
        };
        if !base["arguments"].is_object() {
            base["arguments"] = Value::Object(serde_json::Map::new());
        }
        if !base["arguments"][key].is_array() {
            base["arguments"][key] = Value::Array(Vec::new());
        }
        base["arguments"][key]
            .as_array_mut()
            .context("Invalid launch arguments")?
            .extend(arguments.iter().cloned());
    }

    if let Some(loader_args) = profile["minecraftArguments"].as_str() {
        let base_args = base["minecraftArguments"].as_str().unwrap_or_default();
        base["minecraftArguments"] =
            Value::String(format!("{base_args} {loader_args}").trim().into());
    }
    Ok(())
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn inst_dir(root: &Path, name: &str) -> PathBuf {
    root.join("instances").join(sanitize(name))
}

fn settings_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")))
        .join("ember-launcher")
        .join("settings.json")
}

fn legacy_settings_path() -> PathBuf {
    default_game_root().join("settings.json")
}

fn read_settings_from_disk() -> Result<LauncherSettings> {
    let path = settings_path();
    let source = if path.exists() {
        path
    } else {
        let legacy = legacy_settings_path();
        if legacy.exists() {
            legacy
        } else {
            return Ok(LauncherSettings::default());
        }
    };
    let content = fs::read_to_string(&source)
        .with_context(|| format!("Failed to read {}", source.display()))?;
    serde_json::from_str(&content)
        .with_context(|| format!("Invalid settings in {}", source.display()))
}

fn write_settings_to_disk(settings: &LauncherSettings) -> Result<()> {
    let path = settings_path();
    let parent = path.parent().context("Settings path has no parent")?;
    fs::create_dir_all(parent)?;
    fs::write(path, serde_json::to_string_pretty(settings)?)?;
    Ok(())
}

fn validate_game_directory(directory: &str) -> Result<PathBuf> {
    let directory = directory.trim();
    if directory.is_empty() {
        bail!("Game data folder cannot be empty");
    }
    let path = PathBuf::from(directory);
    if !path.is_absolute() {
        bail!("Game data folder must be an absolute path");
    }
    Ok(path)
}

fn game_root_unlocked() -> Result<PathBuf> {
    let settings = read_settings_from_disk()?;
    validate_game_directory(&settings.game_directory)
}

fn game_root() -> Result<PathBuf> {
    let _guard = SETTINGS_LOCK
        .lock()
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    game_root_unlocked()
}

fn record_playtime(build_name: &str, seconds: u64) -> Result<()> {
    let _guard = SETTINGS_LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("Settings lock is poisoned"))?;
    let path = settings_path();
    if !path.exists() {
        return Ok(());
    }
    let content = fs::read_to_string(&path)?;
    let mut settings: LauncherSettings = serde_json::from_str(&content)?;
    if let Some(build) = settings
        .builds
        .iter_mut()
        .find(|build| build.name == build_name)
    {
        build.playtime_secs = build.playtime_secs.saturating_add(seconds);
        fs::write(path, serde_json::to_string_pretty(&settings)?)?;
    }
    Ok(())
}

fn content_dir(kind: &str) -> Result<&'static str> {
    match kind {
        "mod" => Ok("mods"),
        "resourcepack" => Ok("resourcepacks"),
        "shader" => Ok("shaderpacks"),
        _ => bail!("Unsupported content type: {kind}"),
    }
}

fn load_content(dir: &Path) -> Result<Vec<InstalledItem>> {
    let path = dir.join("ember_content.json");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content =
        fs::read_to_string(&path).with_context(|| format!("Failed to read {}", path.display()))?;
    serde_json::from_str(&content).context("Invalid installed-content metadata")
}

fn save_content(dir: &Path, items: &[InstalledItem]) -> Result<()> {
    fs::create_dir_all(dir)?;
    let content = serde_json::to_string_pretty(items)?;
    fs::write(dir.join("ember_content.json"), content)?;
    Ok(())
}

fn safe_join(root: &Path, relative: &str) -> Result<PathBuf> {
    if relative.is_empty() || relative.contains('\\') {
        bail!("Invalid relative path: {relative}");
    }
    let path = Path::new(relative);
    if path.is_absolute()
        || path
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        bail!("Unsafe relative path: {relative}");
    }
    Ok(root.join(path))
}

fn loader_categories(loader: &str) -> Vec<&'static str> {
    match loader {
        "Fabric" => vec!["fabric"],
        "Quilt" => vec!["quilt", "fabric"],
        "Forge" => vec!["forge"],
        _ => Vec::new(),
    }
}

fn pick_file(version: &Value) -> Option<&Value> {
    let files = version["files"].as_array()?;
    files
        .iter()
        .find(|file| file["primary"] == true)
        .or(files.first())
}

fn install_content(
    client: &Http,
    instance_dir: &Path,
    build: &BuildConfig,
    project_id: &str,
    title: Option<String>,
    kind: &str,
    visited: &mut HashSet<String>,
    depth: usize,
    installed: &mut Vec<InstalledItem>,
    report: &dyn Fn(&str),
) -> Result<usize> {
    if depth > 5 || !visited.insert(project_id.to_string()) {
        return Ok(0);
    }

    let title = match title {
        Some(title) => title,
        None => {
            let project: Value = client
                .get(format!("{MODRINTH}/project/{project_id}"))
                .send()?
                .error_for_status()?
                .json()?;
            project["title"].as_str().unwrap_or(project_id).to_string()
        }
    };
    report(&format!("Installing {title}..."));

    let game_versions = serde_json::to_string(&[build.version.as_str()])?;
    let loaders = serde_json::to_string(&loader_categories(&build.loader))?;
    let mut request = client
        .get(format!("{MODRINTH}/project/{project_id}/version"))
        .query(&[("game_versions", game_versions.as_str())]);
    if kind == "mod" {
        request = request.query(&[("loaders", loaders.as_str())]);
    }
    let versions: Vec<Value> = request.send()?.error_for_status()?.json()?;
    let version = versions
        .iter()
        .find(|version| version["version_type"] == "release")
        .or(versions.first())
        .with_context(|| {
            format!(
                "No compatible version of {title} for {} {}",
                build.version, build.loader
            )
        })?;
    let file = pick_file(version).context("Version has no files")?;
    let url = file["url"].as_str().context("Bad file entry")?;
    let filename = Path::new(file["filename"].as_str().context("Bad file entry")?)
        .file_name()
        .context("Bad file name")?
        .to_string_lossy()
        .into_owned();
    let relative_dir = content_dir(kind)?;
    let destination = safe_join(&instance_dir.join(relative_dir), &filename)?;
    fetch_file(client, url, &destination, file["hashes"]["sha1"].as_str())?;

    if let Some(position) = installed
        .iter()
        .position(|item| item.project_id == project_id)
    {
        let old = installed.remove(position);
        if old.filename != filename {
            if let Ok(old_path) = safe_join(instance_dir, &format!("{}/{}", old.dir, old.filename))
            {
                let _ = fs::remove_file(old_path);
            }
        }
    }
    installed.push(InstalledItem {
        project_id: project_id.to_string(),
        title,
        filename,
        dir: relative_dir.to_string(),
    });

    let mut count = 1;
    if kind == "mod" {
        if let Some(dependencies) = version["dependencies"].as_array() {
            for dependency in dependencies {
                if dependency["dependency_type"] == "required" {
                    if let Some(id) = dependency["project_id"].as_str() {
                        count += install_content(
                            client,
                            instance_dir,
                            build,
                            id,
                            None,
                            kind,
                            visited,
                            depth + 1,
                            installed,
                            report,
                        )?;
                    }
                }
            }
        }
    }
    Ok(count)
}

fn install_modpack(
    client: &Http,
    root: &Path,
    project_id: &str,
    title: &str,
    report: &dyn Fn(&str),
) -> Result<BuildConfig> {
    let versions: Vec<Value> = client
        .get(format!("{MODRINTH}/project/{project_id}/version"))
        .send()?
        .error_for_status()?
        .json()?;
    let version = versions
        .iter()
        .find(|version| version["version_type"] == "release")
        .or(versions.first())
        .context("Modpack has no versions")?;
    let file = pick_file(version).context("Modpack has no files")?;
    let url = file["url"].as_str().context("Bad modpack file entry")?;
    let filename = Path::new(file["filename"].as_str().unwrap_or("pack.mrpack"))
        .file_name()
        .context("Bad modpack file name")?
        .to_string_lossy()
        .into_owned();
    let cache_dir = root.join("cache");
    fs::create_dir_all(&cache_dir)?;
    let archive_path = safe_join(&cache_dir, &filename)?;
    report("Downloading modpack...");
    fetch_file(client, url, &archive_path, file["hashes"]["sha1"].as_str())?;

    let mut archive = zip::ZipArchive::new(fs::File::open(&archive_path)?)?;
    let index: Value = {
        let mut file = archive
            .by_name("modrinth.index.json")
            .context("Not a .mrpack file")?;
        let mut content = String::new();
        file.read_to_string(&mut content)?;
        serde_json::from_str(&content)?
    };
    let dependencies = &index["dependencies"];
    let minecraft_version = dependencies["minecraft"]
        .as_str()
        .context("Modpack has no Minecraft version")?
        .to_string();
    if dependencies["neoforge"].as_str().is_some() {
        bail!("NeoForge modpacks are not supported");
    }
    let (loader, loader_version) = if let Some(version) = dependencies["forge"].as_str() {
        ("Forge", Some(version.to_string()))
    } else if let Some(version) = dependencies["fabric-loader"].as_str() {
        ("Fabric", Some(version.to_string()))
    } else if let Some(version) = dependencies["quilt-loader"].as_str() {
        ("Quilt", Some(version.to_string()))
    } else {
        ("Vanilla", None)
    };

    let instance_dir = inst_dir(root, title);
    let mut jobs = Vec::new();
    for file in index["files"].as_array().context("Invalid modpack index")? {
        if file["env"]["client"].as_str() == Some("unsupported") {
            continue;
        }
        let relative = file["path"].as_str().context("Modpack file has no path")?;
        let destination = safe_join(&instance_dir, relative)?;
        let Some(download_url) = file["downloads"]
            .as_array()
            .and_then(|downloads| downloads.first())
            .and_then(Value::as_str)
        else {
            continue;
        };
        jobs.push(Job {
            url: download_url.to_string(),
            dest: destination,
            sha1: file["hashes"]["sha1"].as_str().map(String::from),
        });
    }
    download_all(client, jobs, &|done, total| {
        report(&format!("Downloading modpack files {done}/{total}"));
    })?;

    report("Extracting modpack overrides...");
    for index in 0..archive.len() {
        let mut file = archive.by_index(index)?;
        let name = file.name().to_string();
        let relative = name
            .strip_prefix("overrides/")
            .or_else(|| name.strip_prefix("client-overrides/"));
        let Some(relative) = relative else {
            continue;
        };
        if file.is_dir() {
            continue;
        }
        let destination = safe_join(&instance_dir, relative)?;
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = fs::File::create(destination)?;
        std::io::copy(&mut file, &mut output)?;
    }

    Ok(BuildConfig {
        name: title.to_string(),
        version: minecraft_version,
        loader: loader.to_string(),
        loader_version,
        cover_image: None,
        cover_position_x: default_cover_position(),
        cover_position_y: default_cover_position(),
        cover_zoom: default_cover_zoom(),
        ram_mb: 4096,
        playtime_secs: 0,
    })
}

fn offline_uuid(name: &str) -> String {
    let h = Sha1::digest(format!("OfflinePlayer:{name}"));
    let mut b: [u8; 16] = h[..16].try_into().unwrap_or([0; 16]);
    b[6] = (b[6] & 0x0f) | 0x30;
    b[8] = (b[8] & 0x3f) | 0x80;
    let x = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &x[..8],
        &x[8..12],
        &x[12..16],
        &x[16..20],
        &x[20..]
    )
}

fn extract_natives(jar: &Path, dest: &Path, exclude: &[String]) -> Result<()> {
    let mut z = zip::ZipArchive::new(fs::File::open(jar)?)?;
    for i in 0..z.len() {
        let mut f = z.by_index(i)?;
        let name = f.name().to_string();
        if f.is_dir()
            || name.starts_with("META-INF")
            || exclude.iter().any(|e| name.starts_with(e.as_str()))
        {
            continue;
        }
        let Some(fname) = Path::new(&name).file_name() else {
            continue;
        };
        let mut out = fs::File::create(dest.join(fname))?;
        std::io::copy(&mut f, &mut out)?;
    }
    Ok(())
}

#[tauri::command]
async fn launch_game(
    app: tauri::AppHandle,
    build: BuildConfig,
    username: String,
    java_override: String,
    jvm_args: String,
    window_width: u32,
    window_height: u32,
    fullscreen: bool,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = game_root().map_err(|error| format!("{error:#}"))?;
        fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        let emit = |msg: &str, p: f32| {
            let _ = app.emit("launch-progress", (msg, p));
        };

        let res = (|| -> Result<()> {
            let client = http()?;
            emit("Fetching version info...", 0.02);
            let vdir = root.join("versions").join(&build.version);
            let vjson_path = vdir.join(format!("{}.json", build.version));
            let vtext = if vjson_path.exists() {
                fs::read_to_string(&vjson_path)?
            } else {
                let manifest: Value = client
                    .get(MANIFEST_URL)
                    .send()?
                    .error_for_status()?
                    .json()?;
                let versions = manifest["versions"]
                    .as_array()
                    .context("Invalid manifest versions")?;
                let ver = versions
                    .iter()
                    .find(|v| v["id"] == build.version)
                    .context("Version not found")?;
                let ver_url = ver["url"].as_str().context("Missing version url")?;
                let t = client.get(ver_url).send()?.error_for_status()?.text()?;
                fs::create_dir_all(&vdir)?;
                fs::write(&vjson_path, &t)?;
                t
            };
            let mut vj: Value = serde_json::from_str(&vtext)?;

            let java = if !java_override.is_empty() && java_override != "auto" {
                java_override.clone()
            } else {
                let required = vj["javaVersion"]["majorVersion"].as_u64().unwrap_or(8) as u32;
                java_for_version(required)?
            };

            let lib_dir = root.join("libraries");
            let mut jobs = Vec::new();
            let mut cp = Vec::new();
            let mut native_jars = Vec::new();
            let mut loader_main_class = None;
            let mut loader_jobs = Vec::new();
            match build.loader.as_str() {
                "Vanilla" => {}
                "Fabric" | "Quilt" => {
                    emit(&format!("Fetching {} loader...", build.loader), 0.04);
                    let (main_class, jobs) = loader_profile(
                        &client,
                        &build.loader,
                        &build.version,
                        build.loader_version.as_deref(),
                        &lib_dir,
                    )?;
                    loader_main_class = Some(main_class);
                    loader_jobs = jobs;
                }
                "Forge" => {
                    let profile = install_forge_family(
                        &client,
                        &java,
                        &root,
                        &build.version,
                        build.loader_version.as_deref(),
                        &|message| emit(message, 0.04),
                    )?;
                    merge_loader_profile(&mut vj, &profile)?;
                }
                loader => bail!("Unsupported mod loader: {loader}"),
            }
            let arch_bits = if cfg!(target_pointer_width = "64") {
                "64"
            } else {
                "32"
            };

            if let Some(libs) = vj["libraries"].as_array() {
                for lib in libs {
                    if !rules_allow(lib.get("rules")) {
                        continue;
                    }
                    let dl = lib.get("downloads");
                    if let Some(a) = dl.and_then(|d| d.get("artifact")) {
                        if let (Some(url), Some(path)) = (a["url"].as_str(), a["path"].as_str()) {
                            let dest = lib_dir.join(path);
                            cp.push(dest.clone());
                            jobs.push(Job {
                                url: url.into(),
                                dest,
                                sha1: a["sha1"].as_str().map(String::from),
                            });
                        }
                    } else if dl.is_none() {
                        if let Some(name) = lib.get("name").and_then(|n| n.as_str()) {
                            let path = maven_path(name);
                            let base = lib["url"].as_str().unwrap_or(LIBS_URL);
                            let dest = lib_dir.join(&path);
                            cp.push(dest.clone());
                            jobs.push(Job {
                                url: format!("{base}{path}"),
                                dest,
                                sha1: None,
                            });
                        }
                    }
                    if let Some(natives) = lib.get("natives").and_then(|n| n.as_object()) {
                        if let Some(cls) = natives.get(os_name()).and_then(|c| c.as_str()) {
                            let cls = cls.replace("${arch}", arch_bits);
                            if let Some(a) = dl
                                .and_then(|d| d.get("classifiers"))
                                .and_then(|c| c.get(&cls))
                            {
                                if let (Some(url), Some(path)) =
                                    (a["url"].as_str(), a["path"].as_str())
                                {
                                    let dest = lib_dir.join(path);
                                    native_jars.push((dest.clone(), Vec::<String>::new()));
                                    jobs.push(Job {
                                        url: url.into(),
                                        dest,
                                        sha1: a["sha1"].as_str().map(String::from),
                                    });
                                }
                            }
                        }
                    }
                }
            }

            let main_class = loader_main_class.unwrap_or_else(|| {
                vj["mainClass"]
                    .as_str()
                    .unwrap_or("net.minecraft.client.main.Main")
                    .to_string()
            });
            for job in &loader_jobs {
                cp.push(job.dest.clone());
            }
            jobs.extend(loader_jobs);

            let client_jar = vdir.join(format!("{}.jar", build.version));
            let client_url = vj["downloads"]["client"]["url"]
                .as_str()
                .context("Missing client jar url")?;
            jobs.push(Job {
                url: client_url.into(),
                dest: client_jar.clone(),
                sha1: vj["downloads"]["client"]["sha1"].as_str().map(String::from),
            });
            cp.push(client_jar);

            download_all(&client, jobs, &|d, t| {
                let f = if t == 0 { 1.0 } else { d as f32 / t as f32 };
                emit(&format!("Libraries {d}/{t}"), 0.05 + 0.30 * f);
            })?;

            let natives_dir = vdir.join("natives");
            let _ = fs::remove_dir_all(&natives_dir);
            fs::create_dir_all(&natives_dir)?;
            for (jar, ex) in &native_jars {
                extract_natives(jar, &natives_dir, ex)?;
            }

            emit("Fetching asset index...", 0.36);
            let asset_id = vj["assetIndex"]["id"]
                .as_str()
                .context("Missing assetIndex id")?;
            let asset_url = vj["assetIndex"]["url"]
                .as_str()
                .context("Missing assetIndex url")?;
            let assets_root = root.join("assets");
            let idx_path = assets_root.join("indexes").join(format!("{asset_id}.json"));
            fetch_file(
                &client,
                asset_url,
                &idx_path,
                vj["assetIndex"]["sha1"].as_str(),
            )?;
            let idx: Value = serde_json::from_slice(&fs::read(&idx_path)?)?;
            let mut hashes = HashSet::new();
            if let Some(objs) = idx["objects"].as_object() {
                for (_, o) in objs {
                    if let Some(h) = o["hash"].as_str() {
                        if h.len() >= 2 {
                            hashes.insert(h.to_string());
                        }
                    }
                }
            }
            let asset_jobs: Vec<Job> = hashes
                .into_iter()
                .map(|h| Job {
                    url: format!("{ASSETS_URL}/{}/{h}", &h[..2]),
                    dest: assets_root.join("objects").join(&h[..2]).join(&h),
                    sha1: Some(h),
                })
                .collect();
            download_all(&client, asset_jobs, &|d, t| {
                let f = if t == 0 { 1.0 } else { d as f32 / t as f32 };
                emit(&format!("Assets {d}/{t}"), 0.36 + 0.58 * f);
            })?;

            let game_dir = inst_dir(&root, &build.name);
            fs::create_dir_all(game_dir.join("mods"))?;

            emit("Launching...", 0.98);
            let sep = if cfg!(windows) { ";" } else { ":" };
            let cp_str = cp
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(sep);
            let mut vars = HashMap::new();
            vars.insert("auth_player_name", username.clone());
            vars.insert("version_name", build.version.clone());
            vars.insert("game_directory", game_dir.to_string_lossy().into_owned());
            vars.insert("assets_root", assets_root.to_string_lossy().into_owned());
            vars.insert("assets_index_name", asset_id.into());
            vars.insert("auth_uuid", offline_uuid(&username));
            vars.insert("auth_access_token", "0".into());
            vars.insert("user_type", "legacy".into());
            vars.insert("version_type", "release".into());
            vars.insert(
                "natives_directory",
                natives_dir.to_string_lossy().into_owned(),
            );
            vars.insert("launcher_name", "Ember".into());
            vars.insert("launcher_version", "0.2".into());
            vars.insert("classpath", cp_str);

            let mut args = vec![
                format!("-Xmx{}M", build.ram_mb),
                format!("-Xms{}M", (build.ram_mb / 4).max(512)),
            ];
            if let Some(jvm) = vj["arguments"]["jvm"].as_array() {
                args.extend(collect_args(Some(&Value::Array(jvm.clone())), &vars));
            } else {
                args.push(format!("-Djava.library.path={}", natives_dir.display()));
                args.push("-cp".into());
                args.push(vars["classpath"].clone());
            }
            args.extend(parse_jvm_arguments(&jvm_args)?);
            args.push(main_class);
            if let Some(game) = vj["arguments"]["game"].as_array() {
                args.extend(collect_args(Some(&Value::Array(game.clone())), &vars));
            }
            if let Some(legacy) = vj["minecraftArguments"].as_str() {
                args.extend(legacy.split_whitespace().map(|s| subst(s, &vars)));
            }
            args.extend([
                "--width".into(),
                window_width.to_string(),
                "--height".into(),
                window_height.to_string(),
            ]);
            if fullscreen {
                args.push("--fullscreen".into());
            }

            let mut child = Command::new(&java)
                .args(&args)
                .current_dir(&game_dir)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            let started_at = Instant::now();

            let app_out = app.clone();
            let out_handle = child.stdout.take().map(|stdout| {
                thread::spawn(move || {
                    for line in BufReader::new(stdout).lines().flatten() {
                        let _ = app_out.emit("game-log", line);
                    }
                })
            });

            let app_err = app.clone();
            let err_handle = child.stderr.take().map(|stderr| {
                thread::spawn(move || {
                    for line in BufReader::new(stderr).lines().flatten() {
                        let _ = app_err.emit("game-log", line);
                    }
                })
            });

            let app_monitor = app.clone();
            let build_name = build.name.clone();
            thread::spawn(move || {
                let result = child.wait();
                if let Some(handle) = out_handle {
                    let _ = handle.join();
                }
                if let Some(handle) = err_handle {
                    let _ = handle.join();
                }
                match result {
                    Ok(status) => {
                        if let Err(error) =
                            record_playtime(&build_name, started_at.elapsed().as_secs())
                        {
                            let _ = app_monitor
                                .emit("game-log", format!("Failed to save playtime: {error:#}"));
                        }
                        let _ = app_monitor
                            .emit("game-log", format!("Process exited with status: {status}"));
                        let _ = app_monitor.emit("game-exit", status.to_string());
                    }
                    Err(error) => {
                        let message = format!("Failed waiting for game process: {error}");
                        let _ = app_monitor.emit("game-log", message.clone());
                        let _ = app_monitor.emit("game-exit", message);
                    }
                }
            });
            emit("Game is running", 1.0);
            Ok(())
        })();

        match res {
            Ok(_) => Ok("OK".into()),
            Err(e) => Err(format!("Error: {e:#}")),
        }
    })
    .await
    .map_err(|e| format!("Join error: {e}"))?
}

#[tauri::command]
fn load_settings() -> Result<LauncherSettings, String> {
    let _guard = SETTINGS_LOCK.lock().map_err(|error| error.to_string())?;
    let migrate_legacy_settings = !settings_path().exists() && legacy_settings_path().exists();
    let mut settings = read_settings_from_disk().map_err(|error| format!("{error:#}"))?;
    settings.normalize_accounts();
    settings.theme = normalize_theme(&settings.theme);
    settings.game_directory = validate_game_directory(&settings.game_directory)
        .map_err(|error| format!("{error:#}"))?
        .to_string_lossy()
        .into_owned();
    if settings.builds.is_empty() {
        settings.builds = LauncherSettings::default().builds;
    }
    settings.selected = settings.selected.min(settings.builds.len() - 1);
    for build in &settings.builds {
        validate_build_cover_image(build.cover_image.as_deref()).map_err(|error| {
            format!("Invalid cover image for build '{}': {error:#}", build.name)
        })?;
        validate_build_cover_position(build.cover_position_x, build.cover_position_y).map_err(
            |error| {
                format!(
                    "Invalid cover position for build '{}': {error:#}",
                    build.name
                )
            },
        )?;
        validate_build_cover_zoom(build.cover_zoom)
            .map_err(|error| format!("Invalid cover size for build '{}': {error:#}", build.name))?;
    }
    settings.default_ram_mb = settings.default_ram_mb.clamp(1024, 32768);
    settings.window_width = settings.window_width.clamp(640, 7680);
    settings.window_height = settings.window_height.clamp(360, 4320);
    settings.log_limit = settings.log_limit.clamp(500, 10000);
    if migrate_legacy_settings {
        write_settings_to_disk(&settings).map_err(|error| format!("{error:#}"))?;
    }
    Ok(settings)
}

#[tauri::command]
fn save_settings(mut settings: LauncherSettings) -> Result<(), String> {
    let _guard = SETTINGS_LOCK.lock().map_err(|error| error.to_string())?;
    settings.normalize_accounts();
    settings.theme = normalize_theme(&settings.theme);
    settings.game_directory = validate_game_directory(&settings.game_directory)
        .map_err(|error| format!("{error:#}"))?
        .to_string_lossy()
        .into_owned();
    for build in &settings.builds {
        validate_build_cover_image(build.cover_image.as_deref()).map_err(|error| {
            format!("Invalid cover image for build '{}': {error:#}", build.name)
        })?;
        validate_build_cover_position(build.cover_position_x, build.cover_position_y).map_err(
            |error| {
                format!(
                    "Invalid cover position for build '{}': {error:#}",
                    build.name
                )
            },
        )?;
        validate_build_cover_zoom(build.cover_zoom)
            .map_err(|error| format!("Invalid cover size for build '{}': {error:#}", build.name))?;
    }
    write_settings_to_disk(&settings).map_err(|error| format!("{error:#}"))
}

#[tauri::command]
fn choose_game_directory(current_path: String) -> Option<String> {
    let mut dialog = rfd::FileDialog::new().set_title("Choose game data folder");
    let current_path = PathBuf::from(current_path);
    if current_path.is_dir() {
        dialog = dialog.set_directory(current_path);
    }
    dialog
        .pick_folder()
        .map(|path| path.to_string_lossy().into_owned())
}

fn validate_build_cover_position(x: u8, y: u8) -> Result<()> {
    if x > 100 || y > 100 {
        bail!("Cover position must be between 0 and 100");
    }
    Ok(())
}

fn validate_build_cover_zoom(zoom: u8) -> Result<()> {
    if !(50..=200).contains(&zoom) {
        bail!("Cover size must be between 50 and 200 percent");
    }
    Ok(())
}

fn validate_build_cover_image(image: Option<&str>) -> Result<()> {
    let Some(image) = image else {
        return Ok(());
    };
    const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
    let (encoded, signature): (&str, &[u8]) =
        if let Some(encoded) = image.strip_prefix("data:image/png;base64,") {
            (encoded, b"\x89PNG\r\n\x1a\n")
        } else if let Some(encoded) = image.strip_prefix("data:image/jpeg;base64,") {
            (encoded, b"\xff\xd8\xff")
        } else {
            bail!("Cover image must be a PNG or JPEG data URL");
        };
    if encoded.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        bail!("Cover image exceeds the 2 MB limit");
    }
    let bytes = BASE64
        .decode(encoded)
        .context("Cover image is not valid base64")?;
    if bytes.len() > MAX_IMAGE_BYTES || !bytes.starts_with(signature) {
        bail!("Cover image is not a valid PNG or JPEG, or exceeds the 2 MB limit");
    }
    Ok(())
}

#[tauri::command]
async fn search_modrinth(
    query: String,
    kind: String,
    version: Option<String>,
    loader: Option<String>,
) -> Result<Vec<Value>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let client = http().map_err(|e| e.to_string())?;
        let project_type = match kind.as_str() {
            "mod" => "mod",
            "modpack" => "modpack",
            "shader" => "shader",
            "resourcepack" => "resourcepack",
            _ => return Err(format!("Unsupported content type: {kind}")),
        };
        let mut facets = vec![vec![format!("project_type:{project_type}")]];
        if project_type != "modpack" {
            if let Some(version) = version {
                facets.push(vec![format!("versions:{version}")]);
            }
        }
        if project_type == "mod" {
            if let Some(loader) = loader {
                let categories = loader_categories(&loader);
                if !categories.is_empty() {
                    facets.push(
                        categories
                            .into_iter()
                            .map(|category| format!("categories:{category}"))
                            .collect(),
                    );
                }
            }
        }

        let f = serde_json::to_string(&facets).map_err(|e| e.to_string())?;
        let index = if query.trim().is_empty() {
            "downloads"
        } else {
            "relevance"
        };

        let res: Value = client
            .get(format!("{MODRINTH}/search"))
            .query(&[
                ("query", query.as_str()),
                ("facets", f.as_str()),
                ("limit", "30"),
                ("index", index),
            ])
            .send()
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?
            .json()
            .map_err(|e| e.to_string())?;
        Ok(res["hits"].as_array().cloned().unwrap_or_default())
    })
    .await
    .map_err(|e| format!("Join error: {e}"))?
}

#[tauri::command]
async fn install_modrinth_content(
    app: tauri::AppHandle,
    build: BuildConfig,
    project_id: String,
    title: String,
    kind: String,
) -> Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<usize> {
        let relative_dir = content_dir(&kind)?;
        if kind == "mod" && !matches!(build.loader.as_str(), "Fabric" | "Quilt" | "Forge") {
            bail!("Select a supported mod-loader build before adding mods");
        }
        let root = game_root()?;
        let instance_dir = inst_dir(&root, &build.name);
        fs::create_dir_all(instance_dir.join(relative_dir))?;
        let client = http()?;
        let mut installed = load_content(&instance_dir)?;
        let mut visited = HashSet::new();
        let report = |message: &str| {
            let _ = app.emit("install-progress", message);
        };
        let count = install_content(
            &client,
            &instance_dir,
            &build,
            &project_id,
            Some(title),
            &kind,
            &mut visited,
            0,
            &mut installed,
            &report,
        )?;
        save_content(&instance_dir, &installed)?;
        Ok(count)
    })
    .await
    .map_err(|error| format!("Join error: {error}"))?
    .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
async fn install_modrinth_modpack(
    app: tauri::AppHandle,
    project_id: String,
    title: String,
) -> Result<BuildConfig, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<BuildConfig> {
        let root = game_root()?;
        fs::create_dir_all(&root)?;
        let client = http()?;
        let report = |message: &str| {
            let _ = app.emit("install-progress", message);
        };
        let build = install_modpack(&client, &root, &project_id, &title, &report)?;
        let _guard = SETTINGS_LOCK
            .lock()
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        let mut settings = read_settings_from_disk()?;
        settings
            .builds
            .retain(|existing| existing.name != build.name);
        settings.builds.push(build.clone());
        settings.selected = settings.builds.len() - 1;
        write_settings_to_disk(&settings)?;
        Ok(build)
    })
    .await
    .map_err(|error| format!("Join error: {error}"))?
    .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
fn list_installed_content(build: BuildConfig) -> Result<Vec<InstalledItem>, String> {
    let root = game_root().map_err(|error| format!("{error:#}"))?;
    load_content(&inst_dir(&root, &build.name)).map_err(|error| format!("{error:#}"))
}

#[tauri::command]
fn remove_installed_content(build: BuildConfig, project_id: String) -> Result<(), String> {
    let root = game_root().map_err(|error| format!("{error:#}"))?;
    let instance_dir = inst_dir(&root, &build.name);
    let mut installed = load_content(&instance_dir).map_err(|error| format!("{error:#}"))?;
    let Some(index) = installed
        .iter()
        .position(|item| item.project_id == project_id)
    else {
        return Err("Installed content was not found".into());
    };
    let item = installed.remove(index);
    let expected_dir = content_dir(match item.dir.as_str() {
        "mods" => "mod",
        "resourcepacks" => "resourcepack",
        "shaderpacks" => "shader",
        _ => return Err("Invalid installed-content directory".into()),
    })
    .map_err(|error| error.to_string())?;
    if item.dir != expected_dir {
        return Err("Invalid installed-content metadata".into());
    }
    let file_path = safe_join(&instance_dir.join(expected_dir), &item.filename)
        .map_err(|error| error.to_string())?;
    fs::remove_file(file_path).map_err(|error| error.to_string())?;
    save_content(&instance_dir, &installed).map_err(|error| error.to_string())
}

#[tauri::command]
fn list_instance_files(build: BuildConfig, kind: String) -> Result<Vec<String>, String> {
    let relative_dir = match kind.as_str() {
        "mods" => "mods",
        "resourcepacks" => "resourcepacks",
        "worlds" => "saves",
        _ => return Err(format!("Unsupported instance folder: {kind}")),
    };
    let root = game_root().map_err(|error| format!("{error:#}"))?;
    let dir = inst_dir(&root, &build.name).join(relative_dir);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut files = fs::read_dir(dir)
        .map_err(|error| error.to_string())?
        .map(|entry| {
            let entry = entry.map_err(|error| error.to_string())?;
            Ok(entry.file_name().to_string_lossy().into_owned())
        })
        .collect::<Result<Vec<_>, String>>()?;
    files.sort_by_key(|name| name.to_lowercase());
    Ok(files)
}

#[tauri::command]
fn open_instance_folder(build: BuildConfig, kind: String) -> Result<(), String> {
    let relative_dir = match kind.as_str() {
        "instance" => "",
        "mods" => "mods",
        "resourcepacks" => "resourcepacks",
        "worlds" => "saves",
        _ => return Err(format!("Unsupported instance folder: {kind}")),
    };
    let root = game_root().map_err(|error| format!("{error:#}"))?;
    let mut folder = inst_dir(&root, &build.name);
    if !relative_dir.is_empty() {
        folder.push(relative_dir);
    }
    fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let opener = if cfg!(target_os = "windows") {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(opener)
        .arg(folder)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Failed to open folder: {error}"))
}

#[tauri::command]
fn open_support_link() -> Result<(), String> {
    let url = "https://t.me/whyka_debug";
    let result = if cfg!(target_os = "windows") {
        Command::new("cmd").args(["/C", "start", "", url]).spawn()
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(url).spawn()
    } else {
        Command::new("xdg-open").arg(url).spawn()
    };
    result
        .map(|_| ())
        .map_err(|error| format!("Failed to open support link: {error}"))
}

fn detect_javas() -> Vec<(u32, String)> {
    let mut cands = vec!["java".to_string()];
    let exe = if cfg!(windows) { "java.exe" } else { "java" };
    let roots = if cfg!(windows) {
        vec![
            "C:\\Program Files\\Java",
            "C:\\Program Files\\Eclipse Adoptium",
        ]
    } else if cfg!(target_os = "macos") {
        vec!["/Library/Java/JavaVirtualMachines"]
    } else {
        vec!["/usr/lib/jvm", "/usr/lib64/jvm", "/opt/jdk"]
    };
    for root in roots {
        if let Ok(rd) = fs::read_dir(root) {
            for e in rd.flatten() {
                for sub in ["bin", "Contents/Home/bin"] {
                    let p = e.path().join(sub).join(exe);
                    if p.exists() {
                        cands.push(p.to_string_lossy().into_owned());
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for c in cands {
        if !seen.insert(c.clone()) {
            continue;
        }
        if let Ok(out_cmd) = Command::new(&c).arg("-version").output() {
            let text = String::from_utf8_lossy(&out_cmd.stderr);
            if let Some(q) = text.split('"').nth(1) {
                if let Some(first) = q.split('.').next() {
                    if let Ok(m) = first.parse::<u32>() {
                        let major = if m == 1 {
                            q.split('.').nth(1).unwrap_or("8").parse().unwrap_or(8)
                        } else {
                            m
                        };
                        out.push((major, c));
                    }
                }
            }
        }
    }
    out
}

#[tauri::command]
async fn detect_java_versions() -> Result<Vec<(u32, String)>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let versions = detect_javas();
        cache_java_versions(&versions);
        versions
    })
    .await
    .map_err(|error| format!("Join error: {error}"))
}

#[tauri::command]
async fn list_minecraft_versions() -> Result<Vec<MinecraftVersion>, String> {
    tauri::async_runtime::spawn_blocking(|| -> Result<Vec<MinecraftVersion>> {
        let manifest: Value = http()?
            .get(MANIFEST_URL)
            .send()?
            .error_for_status()?
            .json()?;
        let versions = manifest["versions"]
            .as_array()
            .context("Invalid Minecraft version manifest")?;
        Ok(versions
            .iter()
            .filter_map(|version| {
                Some(MinecraftVersion {
                    id: version["id"].as_str()?.to_string(),
                    kind: version["type"].as_str()?.to_string(),
                })
            })
            .collect())
    })
    .await
    .map_err(|error| format!("Join error: {error}"))?
    .map_err(|error| format!("{error:#}"))
}

#[tauri::command]
async fn load_player_skin(username: String) -> Result<Option<PlayerSkin>, String> {
    tauri::async_runtime::spawn_blocking(move || fetch_player_skin(&username))
        .await
        .map_err(|error| format!("Join error: {error}"))?
        .map_err(|error| format!("{error:#}"))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .invoke_handler(tauri::generate_handler![
            launch_game,
            load_settings,
            save_settings,
            choose_game_directory,
            search_modrinth,
            install_modrinth_content,
            install_modrinth_modpack,
            list_installed_content,
            remove_installed_content,
            list_instance_files,
            open_instance_folder,
            open_support_link,
            detect_java_versions,
            list_minecraft_versions,
            load_player_skin
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::{
        default_game_directory, ensure_minecraft_launcher_profile, minecraft_username_is_valid,
        normalize_theme, parse_jvm_arguments, safe_join, skin_texture_url,
        validate_build_cover_image, validate_build_cover_position, validate_build_cover_zoom,
        validate_game_directory, BuildConfig, LauncherSettings, BASE64,
    };
    use base64::Engine as _;
    use serde_json::json;
    use std::{
        fs,
        path::Path,
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn safe_join_accepts_nested_relative_paths() {
        assert_eq!(
            safe_join(Path::new("/instance"), "mods/example.jar").unwrap(),
            Path::new("/instance/mods/example.jar")
        );
    }

    #[test]
    fn safe_join_rejects_paths_outside_the_instance() {
        for path in ["../outside.jar", "/outside.jar", "mods\\outside.jar"] {
            assert!(safe_join(Path::new("/instance"), path).is_err());
        }
    }

    #[test]
    fn parses_jvm_arguments_with_quoted_values_and_windows_paths() {
        assert_eq!(
            parse_jvm_arguments(
                r#"-XX:+UseG1GC -Dlabel="value with spaces" -Dpath="C:\Games\Minecraft""#
            )
            .unwrap(),
            [
                "-XX:+UseG1GC",
                "-Dlabel=value with spaces",
                r"-Dpath=C:\Games\Minecraft"
            ]
        );
        assert_eq!(
            parse_jvm_arguments(r"-Dmessage=hello\ world").unwrap(),
            ["-Dmessage=hello world"]
        );
    }

    #[test]
    fn rejects_unclosed_jvm_argument_quotes() {
        assert!(parse_jvm_arguments(r#"-Dlabel="unfinished value"#).is_err());
        assert!(parse_jvm_arguments(" \t ").unwrap().is_empty());
    }

    #[test]
    fn old_settings_default_disable_animations_to_false() {
        let settings: LauncherSettings =
            serde_json::from_value(serde_json::json!({"username": "player"})).unwrap();
        assert!(!settings.disable_animations);
        assert!(settings.jvm_args.is_empty());
    }

    #[test]
    fn legacy_settings_default_game_directory_to_existing_location() {
        let settings: LauncherSettings =
            serde_json::from_value(serde_json::json!({"username": "player"})).unwrap();
        assert_eq!(settings.game_directory, default_game_directory());
    }

    #[test]
    fn game_directory_requires_an_absolute_path() {
        assert!(validate_game_directory("/tmp/ember-data").is_ok());
        assert!(validate_game_directory("relative/ember-data").is_err());
        assert!(validate_game_directory(" ").is_err());
    }

    #[test]
    fn only_dark_and_light_themes_are_accepted() {
        assert_eq!(normalize_theme("light"), "light");
        assert_eq!(normalize_theme("dark"), "dark");
        assert_eq!(normalize_theme("system"), "dark");
    }

    #[test]
    fn validates_minecraft_usernames_for_profile_lookup() {
        assert!(minecraft_username_is_valid("Player_123"));
        assert!(!minecraft_username_is_valid("ab"));
        assert!(!minecraft_username_is_valid("invalid-name"));
        assert!(!minecraft_username_is_valid("name with spaces"));
    }

    #[test]
    fn extracts_only_official_skin_texture_urls() {
        let payload = json!({
            "textures": {
                "SKIN": {
                    "url": "http://textures.minecraft.net/texture/example",
                    "metadata": { "model": "slim" }
                }
            }
        });
        let profile = json!({
            "properties": [{
                "name": "textures",
                "value": BASE64.encode(payload.to_string())
            }]
        });
        assert_eq!(
            skin_texture_url(&profile).unwrap(),
            Some((
                "https://textures.minecraft.net/texture/example".into(),
                true
            ))
        );

        let untrusted = json!({
            "properties": [{
                "name": "textures",
                "value": BASE64.encode(
                    json!({"textures":{"SKIN":{"url":"https://example.com/skin.png"}}})
                        .to_string()
                )
            }]
        });
        assert!(skin_texture_url(&untrusted).is_err());
    }

    #[test]
    fn validates_png_build_cover_images() {
        assert!(validate_build_cover_image(None).is_ok());
        assert!(validate_build_cover_image(Some("data:image/png;base64,iVBORw0KGgo=")).is_ok());
        assert!(validate_build_cover_image(Some("data:image/jpeg;base64,/9j/")).is_ok());
        assert!(validate_build_cover_image(Some("data:image/jpeg;base64,iVBORw0KGgo=")).is_err());
        assert!(validate_build_cover_image(Some("data:image/png;base64,not-base64")).is_err());
        assert!(validate_build_cover_position(0, 100).is_ok());
        assert!(validate_build_cover_position(101, 50).is_err());
        assert!(validate_build_cover_zoom(50).is_ok());
        assert!(validate_build_cover_zoom(200).is_ok());
        assert!(validate_build_cover_zoom(201).is_err());

        let legacy_build: BuildConfig = serde_json::from_value(json!({
            "name": "Old build",
            "version": "1.21.4",
            "loader": "Fabric",
            "ram_mb": 4096
        }))
        .unwrap();
        assert!(legacy_build.cover_image.is_none());
        assert_eq!(legacy_build.cover_position_x, 50);
        assert_eq!(legacy_build.cover_position_y, 50);
        assert_eq!(legacy_build.cover_zoom, 100);
    }

    #[test]
    fn jvm_arguments_round_trip_in_launcher_settings() {
        let mut settings = LauncherSettings::default();
        settings.jvm_args = "-XX:+UseG1GC -Dlabel=\"value with spaces\"".into();
        let saved = serde_json::to_value(settings).unwrap();
        let loaded: LauncherSettings = serde_json::from_value(saved).unwrap();
        assert_eq!(
            loaded.jvm_args,
            "-XX:+UseG1GC -Dlabel=\"value with spaces\""
        );
    }

    #[test]
    fn animation_preference_round_trips() {
        let mut settings = LauncherSettings::default();
        settings.disable_animations = true;
        let saved = serde_json::to_value(settings).unwrap();
        let loaded: LauncherSettings = serde_json::from_value(saved).unwrap();
        assert!(loaded.disable_animations);
    }

    #[test]
    fn legacy_settings_keep_the_existing_nickname_as_an_account() {
        let mut settings: LauncherSettings =
            serde_json::from_value(serde_json::json!({"username": "Alex"})).unwrap();
        settings.normalize_accounts();
        assert_eq!(settings.accounts, vec!["Alex"]);
        assert_eq!(settings.username, "Alex");
    }

    #[test]
    fn selected_account_is_preserved_and_duplicate_names_are_removed() {
        let mut settings: LauncherSettings = serde_json::from_value(serde_json::json!({
            "username": "Steve",
            "accounts": ["Alex", "Steve", "steve"],
            "selected_account": 1
        }))
        .unwrap();
        settings.normalize_accounts();
        assert_eq!(settings.accounts, vec!["Alex", "Steve"]);
        assert_eq!(settings.selected_account, 1);
        assert_eq!(settings.username, "Steve");
    }

    #[test]
    fn localized_vanilla_loader_is_normalized() {
        for localized in ["Ванильная", "Ванільна"] {
            let settings: LauncherSettings = serde_json::from_value(serde_json::json!({
                "builds": [{
                    "name": "Main",
                    "version": "1.21.4",
                    "loader": localized,
                    "ram_mb": 4096
                }]
            }))
            .unwrap();
            assert_eq!(settings.builds[0].loader, "Vanilla");
        }
    }

    #[test]
    fn creates_forge_launcher_profile_only_when_missing() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ember-forge-profile-test-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();

        ensure_minecraft_launcher_profile(&root, "1.21.4").unwrap();
        let profile_path = root.join("launcher_profiles.json");
        let profile: serde_json::Value =
            serde_json::from_slice(&fs::read(&profile_path).unwrap()).unwrap();
        assert_eq!(
            profile["profiles"]["ember-launcher"]["lastVersionId"],
            "1.21.4"
        );

        fs::write(&profile_path, b"{\"existing\":true}").unwrap();
        ensure_minecraft_launcher_profile(&root, "1.21.4").unwrap();
        assert_eq!(
            fs::read_to_string(&profile_path).unwrap(),
            "{\"existing\":true}"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
