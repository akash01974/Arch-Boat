use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::{Config, Paths};
use crate::docker::DockerCli;
use crate::lifecycle::{exec_in_container, StartOptions};
use crate::logs::append_log;
use crate::notify::notify_launch_failure;
use crate::{ArchBoatError, Result};

/// Allowed container icon root directories (after `realpath -e`).
pub const ALLOWED_ICON_ROOTS: &[&str] = &[
    "/usr/share/icons/",
    "/usr/share/pixmaps/",
    "/home/dev/.local/share/icons/",
];

/// Maximum icon file size accepted from container (5 MiB).
pub const MAX_ICON_BYTES: usize = 5 * 1024 * 1024;

/// Supported host icon extensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IconExt {
    Png,
    Svg,
    Xpm,
}

impl IconExt {
    pub fn as_str(self) -> &'static str {
        match self {
            IconExt::Png => "png",
            IconExt::Svg => "svg",
            IconExt::Xpm => "xpm",
        }
    }
}

/// Parsed FreeDesktop `[Desktop Entry]` fields needed for safe export and launch.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DesktopEntry {
    pub entry_type: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    pub exec: String,
    pub icon: Option<String>,
    pub categories: Option<String>,
    pub startup_wm_class: Option<String>,
    pub mime_type: Option<String>,
    pub no_display: bool,
    pub hidden: bool,
    pub terminal: bool,
}

/// Parsed `Exec` command + arguments (never executed through `sh -c`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecSpec {
    pub program: String,
    pub args: Vec<String>,
}

/// Discovered container desktop application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerApp {
    pub app_id: String,
    pub container_desktop_path: String,
    pub entry: DesktopEntry,
    pub exported: bool,
    pub prime: bool,
    #[serde(default)]
    pub icon_data_url: Option<String>,
    #[serde(default)]
    pub launch_count: u64,
    #[serde(default)]
    pub last_used_epoch: u64,
    #[serde(default)]
    pub source: String,
}

/// A user-defined launcher shortcut stored in launcher-state.json (argv-only, no shell).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CustomApp {
    pub id: String,
    pub name: String,
    pub exec_argv: Vec<String>,
    pub icon: Option<String>,
    #[serde(default)]
    pub prime: bool,
    #[serde(default)]
    pub launch_count: u64,
    #[serde(default)]
    pub last_used_epoch: u64,
}

/// Persistent launcher state kept outside config.toml.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LauncherState {
    pub usage: BTreeMap<String, AppUsage>,
    pub custom_apps: Vec<CustomApp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AppUsage {
    #[serde(default)]
    pub launch_count: u64,
    #[serde(default)]
    pub last_used_epoch: u64,
}

pub fn launcher_state_path(paths: &Paths) -> PathBuf {
    paths.data_dir.join("launcher-state.json")
}

pub fn load_launcher_state(paths: &Paths) -> LauncherState {
    fs::read_to_string(launcher_state_path(paths))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_launcher_state(paths: &Paths, state: &LauncherState) -> Result<()> {
    if let Some(parent) = launcher_state_path(paths).parent() {
        fs::create_dir_all(parent).map_err(|source| ArchBoatError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let body = serde_json::to_string_pretty(state)
        .map_err(|e| ArchBoatError::Environment(e.to_string()))?;
    fs::write(launcher_state_path(paths), body).map_err(|source| ArchBoatError::Io {
        path: launcher_state_path(paths),
        source,
    })
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn record_app_launch(paths: &Paths, app_id: &str) -> Result<()> {
    let clean = sanitize_app_id(app_id)?;
    let mut state = load_launcher_state(paths);
    let u = state.usage.entry(clean).or_default();
    u.launch_count = u.launch_count.saturating_add(1);
    u.last_used_epoch = now_epoch();
    save_launcher_state(paths, &state)
}

fn usage_for(state: &LauncherState, app_id: &str) -> (u64, u64) {
    state
        .usage
        .get(app_id)
        .map(|u| (u.launch_count, u.last_used_epoch))
        .unwrap_or((0, 0))
}

fn sort_apps_by_usage(apps: &mut [ContainerApp]) {
    apps.sort_by(|a, b| {
        b.launch_count
            .cmp(&a.launch_count)
            .then(b.last_used_epoch.cmp(&a.last_used_epoch))
            .then(
                a.entry
                    .name
                    .to_lowercase()
                    .cmp(&b.entry.name.to_lowercase()),
            )
            .then(a.app_id.cmp(&b.app_id))
    });
}

fn source_for_path(path: &str) -> String {
    if path.contains("/flatpak/") {
        "flatpak".to_string()
    } else if path.starts_with("/home/") {
        "user".to_string()
    } else if path.starts_with("/usr/local/") {
        "local".to_string()
    } else {
        "system".to_string()
    }
}

fn icon_data_url_for(bytes: &[u8], ext: IconExt) -> Option<String> {
    let mime = match ext {
        IconExt::Png => "image/png",
        IconExt::Svg => "image/svg+xml",
        IconExt::Xpm => return None, // shortcut: XPM not rendered in browser; falls back to initial
    };
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(format!("data:{mime};base64,{b64}"))
}

fn read_cached_icon_data_url(paths: &Paths, app_id: &str) -> Option<String> {
    let clean = sanitize_app_id(app_id).ok()?;
    for (ext, e) in [(IconExt::Png, "png"), (IconExt::Svg, "svg")] {
        let p = paths.icons_dir.join(format!("{clean}.{e}"));
        if let Ok(bytes) = fs::read(&p) {
            if !bytes.is_empty() && bytes.len() <= MAX_ICON_BYTES {
                return icon_data_url_for(&bytes, ext);
            }
        }
    }
    None
}

/// Resolve uncached launcher icons with one container process per batch.
fn fill_launcher_icons(paths: &Paths, cfg: &Config, apps: &mut [ContainerApp]) {
    use base64::Engine as _;
    const SCRIPT: &str = r#"
for name do
  icon=
  case "$name" in
    /*) icon=$name ;;
    */*) ;;
    ?*) for base in /home/dev/.local/share/icons/hicolor /usr/share/icons/hicolor /usr/share/pixmaps; do
          for f in "$base"/{48x48,64x64,128x128,scalable}/apps/"$name".{png,svg} "$base/$name".{png,svg}; do
            if test -f "$f"; then icon=$f; break 2; fi
          done
        done ;;
  esac
  path=$(realpath -e -- "$icon" 2>/dev/null)
  case "$path" in
    /usr/share/icons/*|/usr/share/pixmaps/*|/home/dev/.local/share/icons/*)
      if test -f "$path" && test "$(stat -Lc %s -- "$path")" -le 262144; then
        printf '%s\0' "$path"
        head -c 262144 -- "$path" | base64 -w0
        printf '\0'
        continue
      fi ;;
  esac
  printf '\0\0'
done
"#;
    let missing: Vec<_> = apps
        .iter_mut()
        .filter(|a| a.icon_data_url.is_none() && a.entry.icon.is_some())
        .collect();
    for batch in missing.chunks(64) {
        let mut args = vec![
            "exec".into(),
            cfg.container_name.clone(),
            "bash".into(),
            "-c".into(),
            SCRIPT.into(),
            "archboat".into(),
        ];
        args.extend(
            batch
                .iter()
                .map(|a| a.entry.icon.clone().unwrap_or_default()),
        );
        let Ok(output) = DockerCli::run_capture(&args) else {
            continue;
        };
        let mut fields = output.split('\0');
        for app in batch {
            let (Some(path), Some(data)) = (fields.next(), fields.next()) else {
                break;
            };
            if data.is_empty() || data.len() > 350000 {
                continue;
            }
            let Ok(ext) = validate_container_icon_candidate(path) else {
                continue;
            };
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) else {
                continue;
            };
            let _ = write_icon_bytes_safely(&paths.icons_dir, &app.app_id, ext, &bytes);
        }
    }
    for app in missing {
        app.icon_data_url = read_cached_icon_data_url(paths, &app.app_id);
    }
}

pub fn validate_custom_app(app: &CustomApp) -> Result<()> {
    let _ = sanitize_app_id(&app.id)?;
    if app.name.trim().is_empty() {
        return Err(invalid_desktop("custom app name cannot be empty"));
    }
    validate_desktop_field("Name", &app.name)?;
    if app.exec_argv.is_empty() {
        return Err(invalid_desktop("custom app exec_argv cannot be empty"));
    }
    for (i, arg) in app.exec_argv.iter().enumerate() {
        if arg.is_empty() {
            return Err(invalid_desktop(format!("exec_argv[{i}] cannot be empty")));
        }
        validate_desktop_field(&format!("exec_argv[{i}]"), arg)?;
        if arg.starts_with('-') && i == 0 {
            return Err(invalid_desktop("custom app program cannot start with a dash"));
        }
    }
    let prog = &app.exec_argv[0];
    if prog.contains('/') {
        // allow absolute/relative path but no control chars already checked; reject .. segments
        if prog.split('/').any(|s| s == "..") {
            return Err(invalid_desktop(
                "custom app program path cannot contain '..'",
            ));
        }
    } else {
        // bare command name: restrict to safe chars
        let ok = prog
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-' | '@'));
        if !ok {
            return Err(invalid_desktop("custom app program has unsafe characters"));
        }
    }
    if let Some(icon) = &app.icon {
        validate_desktop_field("Icon", icon)?;
    }
    Ok(())
}

pub fn upsert_custom_app(paths: &Paths, mut app: CustomApp) -> Result<CustomApp> {
    // normalize id
    app.id = sanitize_app_id(&app.id)?;
    // ensure name/id non-confusing
    if app.id.trim().is_empty() {
        return Err(invalid_desktop("custom app id cannot be empty"));
    }
    validate_custom_app(&app)?;
    let mut state = load_launcher_state(paths);
    if let Some(existing) = state.custom_apps.iter_mut().find(|a| a.id == app.id) {
        // preserve usage counters
        app.launch_count = existing.launch_count;
        app.last_used_epoch = existing.last_used_epoch;
        *existing = app.clone();
    } else {
        state.custom_apps.push(app.clone());
    }
    save_launcher_state(paths, &state)?;
    Ok(app)
}

pub fn remove_custom_app(paths: &Paths, app_id: &str) -> Result<bool> {
    let clean = sanitize_app_id(app_id)?;
    let mut state = load_launcher_state(paths);
    let before = state.custom_apps.len();
    state.custom_apps.retain(|a| a.id != clean);
    let removed = state.custom_apps.len() != before;
    if removed {
        save_launcher_state(paths, &state)?;
    }
    Ok(removed)
}

pub fn list_custom_apps(paths: &Paths) -> Vec<CustomApp> {
    let mut state = load_launcher_state(paths);
    // keep usage in sync with usage map
    for app in &mut state.custom_apps {
        let (c, t) = state
            .usage
            .get(&app.id)
            .map(|u| (u.launch_count, u.last_used_epoch))
            .unwrap_or_default();
        if c > app.launch_count {
            app.launch_count = c;
        }
        if t > app.last_used_epoch {
            app.last_used_epoch = t;
        }
    }
    state.custom_apps.sort_by(|a, b| {
        b.launch_count
            .cmp(&a.launch_count)
            .then(b.last_used_epoch.cmp(&a.last_used_epoch))
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    state.custom_apps
}

pub fn launch_custom_app(
    paths: &Paths,
    cfg: &Config,
    app_id: &str,
    prime_override: bool,
    extra_args: &[String],
    start_opts: &StartOptions,
) -> Result<()> {
    let clean = sanitize_app_id(app_id)?;
    let state = load_launcher_state(paths);
    let app = state
        .custom_apps
        .iter()
        .find(|a| a.id == clean)
        .cloned()
        .ok_or_else(|| ArchBoatError::Environment(format!("Custom app '{clean}' not found")))?;
    validate_custom_app(&app)?;
    let res: Result<()> = (|| {
        let _ = crate::lifecycle::start(paths, cfg, start_opts)?;
        let mut cmd = app.exec_argv.clone();
        cmd.extend(extra_args.iter().cloned());
        let use_prime = prime_override || app.prime;
        let code = exec_in_container(paths, cfg, use_prime, true, start_opts, &cmd)?;
        if code != 0 {
            return Err(ArchBoatError::Environment(format!(
                "container exec exited with status {code}"
            )));
        }
        Ok(())
    })();
    if res.is_ok() {
        let _ = record_app_launch(paths, &clean);
    } else if let Err(ref err) = res {
        notify_launch_failure(&paths.logs_dir, &clean, &err.to_string());
    }
    res
}

fn invalid_desktop(reason: impl Into<String>) -> ArchBoatError {
    ArchBoatError::InvalidDesktopEntry {
        reason: reason.into(),
    }
}

/// Validate and normalize an `app-id` to `^[a-z0-9][a-z0-9._-]{0,63}$` (rejecting `/`, `..`,
/// leading `.`/`-`, empty strings, `>64` chars, whitespace, and disallowed punctuation).
pub fn sanitize_app_id(raw: &str) -> Result<String> {
    let trimmed = raw.strip_suffix(".desktop").unwrap_or(raw);
    if trimmed.is_empty() {
        return Err(invalid_desktop("app-id cannot be empty"));
    }
    if trimmed.len() > 64 {
        return Err(invalid_desktop("app-id exceeds 64 characters"));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return Err(invalid_desktop(format!(
            "app-id '{raw}' contains disallowed path characters"
        )));
    }
    let normalized = trimmed.to_ascii_lowercase();
    let mut chars = normalized.chars();
    let Some(first) = chars.next() else {
        return Err(invalid_desktop("app-id cannot be empty"));
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(invalid_desktop(format!(
            "app-id '{raw}' must start with [a-z0-9]"
        )));
    }
    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
    {
        return Err(invalid_desktop(format!(
            "app-id '{raw}' contains disallowed characters"
        )));
    }
    Ok(normalized)
}

/// Reject `\n`, `\r`, `\0`, and any ASCII control character in a `.desktop` field value.
pub fn validate_desktop_field<'a>(key: &str, val: &'a str) -> Result<&'a str> {
    if val
        .chars()
        .any(|c| c == '\n' || c == '\r' || c == '\0' || c.is_control())
    {
        return Err(invalid_desktop(format!(
            "field '{key}' contains newline, NUL, or control characters"
        )));
    }
    Ok(val)
}

/// Validate every exported field of a [`DesktopEntry`].
pub fn validate_desktop_entry(entry: &DesktopEntry) -> Result<()> {
    validate_desktop_field("Type", &entry.entry_type)?;
    validate_desktop_field("Name", &entry.name)?;
    validate_desktop_field("Exec", &entry.exec)?;
    if let Some(v) = &entry.generic_name {
        validate_desktop_field("GenericName", v)?;
    }
    if let Some(v) = &entry.comment {
        validate_desktop_field("Comment", v)?;
    }
    if let Some(v) = &entry.icon {
        validate_desktop_field("Icon", v)?;
    }
    if let Some(v) = &entry.categories {
        validate_desktop_field("Categories", v)?;
    }
    if let Some(v) = &entry.startup_wm_class {
        validate_desktop_field("StartupWMClass", v)?;
    }
    if let Some(v) = &entry.mime_type {
        validate_desktop_field("MimeType", v)?;
    }
    if entry.name.trim().is_empty() {
        return Err(invalid_desktop("Desktop Entry missing Name"));
    }
    if entry.exec.trim().is_empty() {
        return Err(invalid_desktop("Desktop Entry missing Exec"));
    }
    Ok(())
}

/// Parse a FreeDesktop `[Desktop Entry]` file in pure Rust, validating every field against
/// newline/NUL/control-character injection.
pub fn parse_desktop_entry(content: &str) -> Result<DesktopEntry> {
    if content.contains('\0') {
        return Err(invalid_desktop("desktop entry contains NUL byte"));
    }
    let mut in_desktop_entry = false;
    let mut found_section = false;
    let mut entry = DesktopEntry::default();

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.chars().any(|c| c.is_control()) {
            return Err(invalid_desktop(
                "desktop entry line contains control characters",
            ));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if trimmed == "[Desktop Entry]" {
                in_desktop_entry = true;
                found_section = true;
            } else {
                in_desktop_entry = false;
            }
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        validate_desktop_field(key, val)?;

        match key {
            "Type" => entry.entry_type = val.to_string(),
            "Name" => entry.name = val.to_string(),
            "GenericName" => entry.generic_name = Some(val.to_string()),
            "Comment" => entry.comment = Some(val.to_string()),
            "Exec" => entry.exec = val.to_string(),
            "Icon" => entry.icon = Some(val.to_string()),
            "Categories" => entry.categories = Some(val.to_string()),
            "StartupWMClass" => entry.startup_wm_class = Some(val.to_string()),
            "MimeType" => entry.mime_type = Some(val.to_string()),
            "NoDisplay" => entry.no_display = val.eq_ignore_ascii_case("true"),
            "Hidden" => entry.hidden = val.eq_ignore_ascii_case("true"),
            "Terminal" => entry.terminal = val.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if !found_section {
        return Err(invalid_desktop("missing [Desktop Entry] header"));
    }
    validate_desktop_entry(&entry)?;
    Ok(entry)
}

fn strip_field_codes_from_token(tok: &str) -> Option<String> {
    // Replace `%%` with a placeholder while stripping single `%X` field codes.
    let mut out = String::with_capacity(tok.len());
    let mut chars = tok.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.peek().copied() {
                Some('%') => {
                    chars.next();
                    out.push('%');
                }
                Some(
                    'u' | 'U' | 'f' | 'F' | 'i' | 'c' | 'k' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm',
                ) => {
                    chars.next();
                    // If preceded immediately by `=` (e.g. `--flag=%U`), trim that `=`.
                    if out.ends_with('=') {
                        out.pop();
                    }
                }
                _ => out.push(c),
            }
        } else {
            out.push(c);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Parse a FreeDesktop `Exec` string into discrete `program` + `args` per Desktop Entry quoting
/// rules, stripping field codes (`%u`, `%U`, `%f`, `%F`, `%i`, `%c`, `%k`) without invoking `sh`.
pub fn parse_exec_tokens(exec: &str) -> Result<ExecSpec> {
    validate_desktop_field("Exec", exec)?;

    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_quotes = false;
    let mut chars = exec.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            match c {
                '"' => {
                    in_quotes = false;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    } else {
                        return Err(invalid_desktop("dangling backslash in Exec"));
                    }
                }
                other => current.push(other),
            }
        } else {
            match c {
                '"' => {
                    in_quotes = true;
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                '\\' => {
                    in_token = true;
                    if let Some(next) = chars.next() {
                        current.push(next);
                    } else {
                        return Err(invalid_desktop("dangling backslash in Exec"));
                    }
                }
                other => {
                    in_token = true;
                    current.push(other);
                }
            }
        }
    }
    if in_quotes {
        return Err(invalid_desktop("unterminated quote in Exec"));
    }
    if in_token {
        tokens.push(current);
    }

    let cleaned: Vec<String> = tokens
        .into_iter()
        .filter_map(|t| strip_field_codes_from_token(&t))
        .collect();

    let Some((program, args)) = cleaned.split_first() else {
        return Err(invalid_desktop("Exec resolved to empty command"));
    };

    Ok(ExecSpec {
        program: program.clone(),
        args: args.to_vec(),
    })
}

/// Render a managed host `.desktop` file invoking `<archboat_bin> launch <app_id> [--prime] %U`.
pub fn render_host_desktop_entry(
    app_id: &str,
    entry: &DesktopEntry,
    archboat_bin: &Path,
    host_icon: Option<&Path>,
    prime: bool,
) -> Result<String> {
    let clean_id = sanitize_app_id(app_id)?;
    validate_desktop_entry(entry)?;
    let bin_str = archboat_bin.to_string_lossy();
    validate_desktop_field("archboat_bin", &bin_str)?;

    let mut out = String::new();
    out.push_str("[Desktop Entry]\n");
    out.push_str("Type=Application\n");
    out.push_str(&format!("Name={} (ArchBoat)\n", entry.name));
    if let Some(gn) = &entry.generic_name {
        out.push_str(&format!("GenericName={gn}\n"));
    }
    if let Some(comment) = &entry.comment {
        out.push_str(&format!("Comment={comment}\n"));
    }
    if let Some(icon_path) = host_icon {
        let icon_str = icon_path.to_string_lossy();
        validate_desktop_field("Icon", &icon_str)?;
        out.push_str(&format!("Icon={icon_str}\n"));
    }
    let prime_flag = if prime { " --prime" } else { "" };
    out.push_str(&format!(
        "Exec={bin_str} launch {clean_id}{prime_flag} %U\n"
    ));
    if let Some(cats) = &entry.categories {
        out.push_str(&format!("Categories={cats}\n"));
    }
    if let Some(wm) = &entry.startup_wm_class {
        out.push_str(&format!("StartupWMClass={wm}\n"));
    }
    if let Some(mime) = &entry.mime_type {
        out.push_str(&format!("MimeType={mime}\n"));
    }
    out.push_str(&format!(
        "Terminal={}\n",
        if entry.terminal { "true" } else { "false" }
    ));
    out.push_str("X-ArchBoat-Managed=true\n");
    out.push_str(&format!("X-ArchBoat-AppId={clean_id}\n"));
    Ok(out)
}

/// Validate a resolved (`realpath -e`) container icon path against allowed icon roots and
/// supported image extensions (`.png`, `.svg`, `.xpm`).
pub fn validate_container_icon_candidate(resolved_path: &str) -> Result<IconExt> {
    validate_desktop_field("IconPath", resolved_path)?;
    if !resolved_path.starts_with('/') || resolved_path.contains("..") {
        return Err(invalid_desktop(format!(
            "icon path '{resolved_path}' is not canonical or escapes root"
        )));
    }
    if !ALLOWED_ICON_ROOTS
        .iter()
        .any(|root| resolved_path.starts_with(root))
    {
        return Err(invalid_desktop(format!(
            "icon path '{resolved_path}' is outside allowed icon roots"
        )));
    }
    let lower = resolved_path.to_ascii_lowercase();
    if lower.ends_with(".png") {
        Ok(IconExt::Png)
    } else if lower.ends_with(".svg") {
        Ok(IconExt::Svg)
    } else if lower.ends_with(".xpm") {
        Ok(IconExt::Xpm)
    } else {
        Err(invalid_desktop(format!(
            "unsupported icon extension for '{resolved_path}' (expected .png, .svg, or .xpm)"
        )))
    }
}

/// Write verified icon bytes to `<icons_dir>/<app_id>.<ext>` without following symlinks
/// (`O_NOFOLLOW` + atomic rename).
pub fn write_icon_bytes_safely(
    icons_dir: &Path,
    app_id: &str,
    ext: IconExt,
    bytes: &[u8],
) -> Result<PathBuf> {
    let clean_id = sanitize_app_id(app_id)?;
    if bytes.len() > MAX_ICON_BYTES {
        return Err(invalid_desktop(format!(
            "icon exceeds {} byte limit",
            MAX_ICON_BYTES
        )));
    }
    fs::create_dir_all(icons_dir).map_err(|source| ArchBoatError::Io {
        path: icons_dir.to_path_buf(),
        source,
    })?;

    let dest = icons_dir.join(format!("{clean_id}.{}", ext.as_str()));
    if let Ok(meta) = fs::symlink_metadata(&dest) {
        if meta.file_type().is_symlink() {
            return Err(invalid_desktop(format!(
                "refusing to overwrite symlinked icon target {}",
                dest.display()
            )));
        }
    }

    let tmp_path = icons_dir.join(format!(".{clean_id}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp_path);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp_path)
            .map_err(|source| ArchBoatError::Io {
                path: tmp_path.clone(),
                source,
            })?;
        f.write_all(bytes).map_err(|source| ArchBoatError::Io {
            path: tmp_path.clone(),
            source,
        })?;
    }
    fs::rename(&tmp_path, &dest).map_err(|source| ArchBoatError::Io {
        path: dest.clone(),
        source,
    })?;
    Ok(dest)
}

/// Resolve, validate, and stream an icon from inside `container` in one `docker exec` call
/// (avoiding `docker cp -L` and multi-exec TOCTOU races).
pub fn copy_icon_safely(
    container: &str,
    icon_spec: &str,
    icons_dir: &Path,
    app_id: &str,
) -> Result<Option<PathBuf>> {
    validate_desktop_field("Icon", icon_spec)?;
    let trimmed = icon_spec.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let script = format!(
        r#"
spec="$1"
resolved=""
case "$spec" in
  /*)
    resolved=$(realpath -e -- "$spec" 2>/dev/null) || exit 4
    ;;
  *)
    for base in /home/dev/.local/share/icons/hicolor /usr/share/icons/hicolor /usr/share/icons; do
      for ext in svg png xpm; do
        p=$(find "$base" -maxdepth 4 \( -type f -o -type l \) -name "$spec.$ext" 2>/dev/null | head -n 1)
        if [ -n "$p" ]; then
          resolved=$(realpath -e -- "$p" 2>/dev/null) && break 2
        fi
      done
    done
    if [ -z "$resolved" ]; then
      for ext in svg png xpm; do
        if [ -e "/usr/share/pixmaps/$spec.$ext" ]; then
          resolved=$(realpath -e -- "/usr/share/pixmaps/$spec.$ext" 2>/dev/null) && break
        fi
      done
    fi
    [ -n "$resolved" ] || exit 4
    ;;
esac
case "$resolved" in
  /usr/share/icons/*|/usr/share/pixmaps/*|/home/dev/.local/share/icons/*) ;;
  *) exit 5 ;;
esac
[ -f "$resolved" ] && [ ! -L "$resolved" ] || exit 6
size=$(stat -c %s -- "$resolved" 2>/dev/null) || exit 6
[ "$size" -le {max} ] || exit 7
printf '%s\0' "$resolved"
exec head -c {limit} -- "$resolved"
"#,
        max = MAX_ICON_BYTES,
        limit = MAX_ICON_BYTES + 1
    );

    let out = Command::new("docker")
        .args(["exec", container, "sh", "-c", &script, "archboat-icon", trimmed])
        .output()
        .map_err(|e| ArchBoatError::DockerCommand {
            command: "copy-icon".to_string(),
            message: e.to_string(),
        })?;

    match out.status.code() {
        Some(0) => {}
        Some(4) => return Ok(None),
        Some(5) => {
            return Err(invalid_desktop(
                "container icon resolves outside allowed icon roots",
            ));
        }
        Some(6) => {
            return Err(invalid_desktop("container icon is not a regular file"));
        }
        Some(7) => {
            return Err(invalid_desktop(format!(
                "container icon exceeds {} byte limit",
                MAX_ICON_BYTES
            )));
        }
        _ => {
            return Err(ArchBoatError::DockerCommand {
                command: "copy-icon".to_string(),
                message: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
    }

    let Some(nul_pos) = out.stdout.iter().position(|&b| b == 0) else {
        return Err(invalid_desktop("malformed icon stream header"));
    };
    let resolved = std::str::from_utf8(&out.stdout[..nul_pos])
        .map_err(|_| invalid_desktop("non-UTF-8 icon path"))?;
    let bytes = &out.stdout[nul_pos + 1..];
    let ext = validate_container_icon_candidate(resolved)?;
    if bytes.len() > MAX_ICON_BYTES {
        return Err(invalid_desktop(format!(
            "container icon '{resolved}' exceeds {} byte limit",
            MAX_ICON_BYTES
        )));
    }

    let written = write_icon_bytes_safely(icons_dir, app_id, ext, bytes)?;
    Ok(Some(written))
}

/// Remove a managed `archboat-<app_id>.desktop` file and its cached icon, ONLY if the desktop
/// file matches `archboat-*.desktop` and contains `X-ArchBoat-Managed=true`.
pub fn remove_managed_host_desktop(
    applications_dir: &Path,
    icons_dir: &Path,
    app_id: &str,
) -> Result<bool> {
    let clean_id = sanitize_app_id(app_id)?;
    let filename = format!("archboat-{clean_id}.desktop");
    let desktop_path = applications_dir.join(&filename);
    if !desktop_path.exists() {
        return Ok(false);
    }
    let content = fs::read_to_string(&desktop_path).map_err(|source| ArchBoatError::Io {
        path: desktop_path.clone(),
        source,
    })?;
    let is_managed = content
        .lines()
        .any(|line| line.trim() == "X-ArchBoat-Managed=true");
    if !is_managed {
        return Ok(false);
    }

    fs::remove_file(&desktop_path).map_err(|source| ArchBoatError::Io {
        path: desktop_path,
        source,
    })?;
    for ext in ["png", "svg", "xpm"] {
        let icon = icons_dir.join(format!("{clean_id}.{ext}"));
        if icon.exists() {
            let _ = fs::remove_file(icon);
        }
    }
    Ok(true)
}

fn refresh_desktop_db(applications_dir: &Path) {
    let _ = Command::new("update-desktop-database")
        .arg(applications_dir)
        .status();
}

const DESKTOP_DIRS: &[&str] = &[
    "/usr/share/applications",
    "/usr/local/share/applications",
    "/home/dev/.local/share/applications",
    "/var/lib/flatpak/exports/share/applications",
    "/home/dev/.local/share/flatpak/exports/share/applications",
];

fn list_container_desktop_paths(container: &str) -> Result<Vec<String>> {
    // Broad discovery (incl user/flatpak) in one exec.
    let dirs = DESKTOP_DIRS.join(" ");
    let script = format!(
        r#"
for d in {dirs}; do
  [ -d "$d" ] && find -L "$d" -maxdepth 2 -type f -name '*.desktop' 2>/dev/null
done | sort -u
"#
    );
    let out = DockerCli::run_capture(&[
        "exec".to_string(),
        container.to_string(),
        "sh".to_string(),
        "-c".to_string(),
        script,
    ])?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect())
}

const BATCH_READ_DESKTOP_SCRIPT: &str = r#"
for f in "$@"; do
  if [ -f "$f" ]; then
    printf '###PATH:%s\0' "$f"
    cat -- "$f" 2>/dev/null || true
    printf '\0###END###\0'
  fi
done
"#;

/// Batched read of desktop files in one docker exec. Paths are passed as argv (never interpolated).
/// Records are NUL-delimited: ###PATH:<path>\0<content>\0###END###\0
fn read_container_desktop_files_batched(
    container: &str,
    paths: &[String],
) -> Vec<(String, String)> {
    if paths.is_empty() {
        return Vec::new();
    }
    let mut cmd: Vec<String> = vec![
        "exec".to_string(),
        container.to_string(),
        "sh".to_string(),
        "-c".to_string(),
        BATCH_READ_DESKTOP_SCRIPT.to_string(),
        "--".to_string(),
    ];
    cmd.extend(paths.iter().cloned());
    let out = match DockerCli::run_capture(&cmd) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    parse_batched_desktop_output(&out)
}

fn parse_batched_desktop_output(out: &str) -> Vec<(String, String)> {
    // Prefer NUL-delimited format: ###PATH:<path>\0<content>\0###END###\0
    if out.contains('\0') {
        let mut res: Vec<(String, String)> = Vec::new();
        let parts: Vec<&str> = out.split('\0').collect();
        let mut i = 0;
        while i < parts.len() {
            let part = parts[i];
            if let Some(rest) = part.strip_prefix("###PATH:") {
                let path = rest.trim().to_string();
                let content = parts.get(i + 1).unwrap_or(&"").to_string();
                if !path.is_empty() {
                    res.push((path, content));
                }
                i += 3; // path, content, END marker
                continue;
            }
            i += 1;
        }
        if !res.is_empty() {
            return res;
        }
    }
    // Legacy newline-delimited format (tolerant)
    let mut res: Vec<(String, String)> = Vec::new();
    if out.contains("###PATH:") {
        let mut cur_path: Option<String> = None;
        let mut buf = String::new();
        for line in out.lines() {
            if let Some(rest) = line.strip_prefix("###PATH:") {
                if let Some(p) = cur_path.take() {
                    res.push((p, std::mem::take(&mut buf)));
                }
                cur_path = Some(rest.trim().to_string());
                buf.clear();
            } else if line.trim() == "###END###" {
                if let Some(p) = cur_path.take() {
                    let content = buf.trim_end_matches('\n').to_string();
                    res.push((p, content));
                    buf.clear();
                }
            } else if cur_path.is_some() {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(line);
            }
        }
        if let Some(p) = cur_path {
            res.push((p, buf));
        }
    }
    res
}

fn app_id_from_desktop_path(path: &str) -> Result<String> {
    let base = Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| invalid_desktop(format!("invalid desktop path '{path}'")))?;
    sanitize_app_id(base)
}

/// Discover GUI applications inside the running container.
pub fn list_container_apps(paths: &Paths, cfg: &Config) -> Result<Vec<ContainerApp>> {
    list_container_apps_inner(paths, cfg, true)
}

/// Core discovery. When `include_icons` is false, skip icon I/O (used by export/launch lookups).
fn list_container_apps_inner(
    paths: &Paths,
    cfg: &Config,
    include_icons: bool,
) -> Result<Vec<ContainerApp>> {
    let desktop_paths = list_container_desktop_paths(&cfg.container_name)?;
    let batched = read_container_desktop_files_batched(&cfg.container_name, &desktop_paths);
    let state = load_launcher_state(paths);
    let mut apps = Vec::new();
    let mut seen_ids = BTreeSet::new();

    let mut entries: Vec<(String, String)> = batched;
    // Fallback: if batching yielded nothing but we did find paths (odd container), read per-file.
    if entries.is_empty() && !desktop_paths.is_empty() {
        for p in &desktop_paths {
            if let Ok(content) = DockerCli::run_capture(&[
                "exec".to_string(),
                cfg.container_name.clone(),
                "cat".to_string(),
                "--".to_string(),
                p.clone(),
            ]) {
                entries.push((p.clone(), content));
            }
        }
    }

    for (path, content) in entries {
        let Ok(app_id) = app_id_from_desktop_path(&path) else {
            continue;
        };
        if !seen_ids.insert(app_id.clone()) {
            continue;
        }
        let Ok(entry) = parse_desktop_entry(&content) else {
            continue;
        };
        if entry.entry_type != "Application" || entry.no_display || entry.hidden {
            continue;
        }
        let exported = paths
            .applications_dir
            .join(format!("archboat-{app_id}.desktop"))
            .exists();
        let prime = cfg.prime_apps.get(&app_id).copied().unwrap_or(false);
        let (launch_count, last_used_epoch) = usage_for(&state, &app_id);
        let source = source_for_path(&path);
        let mut app = ContainerApp {
            app_id,
            container_desktop_path: path,
            entry,
            exported,
            prime,
            icon_data_url: None,
            launch_count,
            last_used_epoch,
            source,
        };
        if include_icons {
            // Only read host-cached icons during listing (no per-app docker exec).
            // Icons get cached when an app is exported or when explicitly requested.
            app.icon_data_url = read_cached_icon_data_url(paths, &app.app_id);
        }
        apps.push(app);
    }
    if include_icons {
        fill_launcher_icons(paths, cfg, &mut apps);
    }
    sort_apps_by_usage(&mut apps);
    Ok(apps)
}

fn find_container_app_by_id(paths: &Paths, cfg: &Config, app_id: &str) -> Result<ContainerApp> {
    let clean_id = sanitize_app_id(app_id)?;
    let apps = list_container_apps_inner(paths, cfg, false)?;
    apps.into_iter()
        .find(|a| a.app_id == clean_id)
        .ok_or_else(|| {
            ArchBoatError::Environment(format!(
                "App '{clean_id}' not found in container '{}'",
                cfg.container_name
            ))
        })
}

/// Write a managed host `.desktop` file atomically without following symlinks (`O_NOFOLLOW`).
pub fn write_host_desktop_safely(
    applications_dir: &Path,
    app_id: &str,
    rendered: &str,
) -> Result<PathBuf> {
    let clean_id = sanitize_app_id(app_id)?;
    fs::create_dir_all(applications_dir).map_err(|source| ArchBoatError::Io {
        path: applications_dir.to_path_buf(),
        source,
    })?;
    let dest = applications_dir.join(format!("archboat-{clean_id}.desktop"));
    if let Ok(meta) = fs::symlink_metadata(&dest) {
        if meta.file_type().is_symlink() {
            return Err(invalid_desktop(format!(
                "refusing to overwrite symlinked desktop target {}",
                dest.display()
            )));
        }
    }
    let tmp_path = applications_dir.join(format!(".archboat-{clean_id}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp_path);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp_path)
            .map_err(|source| ArchBoatError::Io {
                path: tmp_path.clone(),
                source,
            })?;
        f.write_all(rendered.as_bytes()).map_err(|source| ArchBoatError::Io {
            path: tmp_path.clone(),
            source,
        })?;
    }
    fs::rename(&tmp_path, &dest).map_err(|source| ArchBoatError::Io {
        path: dest.clone(),
        source,
    })?;
    Ok(dest)
}

/// Export a container `.desktop` app to `<applications_dir>/archboat-<app-id>.desktop` and copy
/// its icon safely into `paths.icons_dir`.
pub fn export_app(
    paths: &Paths,
    cfg: &mut Config,
    app_id: &str,
    archboat_bin: &Path,
) -> Result<PathBuf> {
    let app = find_container_app_by_id(paths, cfg, app_id)?;
    let host_icon = match &app.entry.icon {
        Some(icon_spec) => copy_icon_safely(
            &cfg.container_name,
            icon_spec,
            &paths.icons_dir,
            &app.app_id,
        )
        .unwrap_or(None),
        None => None,
    };

    let rendered = render_host_desktop_entry(
        &app.app_id,
        &app.entry,
        archboat_bin,
        host_icon.as_deref(),
        app.prime,
    )?;

    let dest = write_host_desktop_safely(&paths.applications_dir, &app.app_id, &rendered)?;

    // Validate with `desktop-file-validate` when installed on host.
    if let Ok(out) = Command::new("desktop-file-validate").arg(&dest).output() {
        if !out.status.success() {
            let _ = fs::remove_file(&dest);
            return Err(invalid_desktop(format!(
                "desktop-file-validate rejected {}: {}",
                dest.display(),
                String::from_utf8_lossy(&out.stdout).trim()
            )));
        }
    }
    refresh_desktop_db(&paths.applications_dir);

    cfg.unexported_apps.retain(|id| id != &app.app_id);
    if !cfg.exported_apps.contains(&app.app_id) {
        cfg.exported_apps.push(app.app_id.clone());
    }
    cfg.save(&paths.config_file)?;
    let _ = append_log(
        &paths.logs_dir,
        "INFO",
        &format!("Exported app '{}' to {}", app.app_id, dest.display()),
    );
    Ok(dest)
}

/// Unexport a managed app and record it in `cfg.unexported_apps` so package sync won't re-add it.
pub fn unexport_app(paths: &Paths, cfg: &mut Config, app_id: &str) -> Result<bool> {
    let clean_id = sanitize_app_id(app_id)?;
    let removed =
        remove_managed_host_desktop(&paths.applications_dir, &paths.icons_dir, &clean_id)?;
    if removed {
        refresh_desktop_db(&paths.applications_dir);
    }
    cfg.exported_apps.retain(|id| id != &clean_id);
    if !cfg.unexported_apps.contains(&clean_id) {
        cfg.unexported_apps.push(clean_id.clone());
    }
    cfg.save(&paths.config_file)?;
    Ok(removed)
}

/// Inspect `pacman -Ql -- <pkgs>` inside the container and auto-export `.desktop` files owned by
/// `pkgs` unless opted out in `cfg.unexported_apps` (`3A`).
pub fn sync_package_owned_apps(
    paths: &Paths,
    cfg: &mut Config,
    pkgs: &[String],
    archboat_bin: &Path,
) -> Result<Vec<String>> {
    if pkgs.is_empty() {
        return Ok(Vec::new());
    }
    let mut cmd = vec![
        "exec".to_string(),
        cfg.container_name.clone(),
        "pacman".to_string(),
        "-Ql".to_string(),
        "--".to_string(),
    ];
    cmd.extend(pkgs.iter().cloned());
    let out = DockerCli::run_capture(&cmd)?;

    let mut exported = Vec::new();
    for line in out.lines() {
        let Some((_pkg, file_path)) = line.split_once(' ') else {
            continue;
        };
        let file_path = file_path.trim();
        if (file_path.starts_with("/usr/share/applications/")
            || file_path.starts_with("/home/dev/.local/share/applications/"))
            && file_path.ends_with(".desktop")
        {
            if let Ok(app_id) = app_id_from_desktop_path(file_path) {
                if cfg.unexported_apps.contains(&app_id) {
                    continue;
                }
                if export_app(paths, cfg, &app_id, archboat_bin).is_ok() {
                    exported.push(app_id);
                }
            }
        }
    }
    Ok(exported)
}

/// Remove exported `.desktop` entries that no longer exist in the container (e.g. after `pkg remove`).
pub fn cleanup_removed_exported_apps(paths: &Paths, cfg: &mut Config) -> Result<Vec<String>> {
    let present_ids: BTreeSet<String> = list_container_apps(paths, cfg)?
        .into_iter()
        .map(|a| a.app_id)
        .collect();
    let mut removed = Vec::new();
    let tracked = cfg.exported_apps.clone();
    for app_id in tracked {
        if !present_ids.contains(&app_id)
            && remove_managed_host_desktop(&paths.applications_dir, &paths.icons_dir, &app_id)?
        {
            cfg.exported_apps.retain(|id| id != &app_id);
            removed.push(app_id);
        }
    }
    if !removed.is_empty() {
        refresh_desktop_db(&paths.applications_dir);
        cfg.save(&paths.config_file)?;
    }
    Ok(removed)
}

/// Remove all `archboat-*.desktop` files in `paths.applications_dir` that carry
/// `X-ArchBoat-Managed=true`, plus their cached icons (used by `destroy --purge-home`).
pub fn cleanup_all_managed_host_desktops(paths: &Paths) -> Result<Vec<String>> {
    if !paths.applications_dir.exists() {
        return Ok(Vec::new());
    }
    let mut removed = Vec::new();
    for entry in fs::read_dir(&paths.applications_dir).map_err(|source| ArchBoatError::Io {
        path: paths.applications_dir.clone(),
        source,
    })? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(stem) = name_str
            .strip_prefix("archboat-")
            .and_then(|s| s.strip_suffix(".desktop"))
        {
            if let Ok(clean_id) = sanitize_app_id(stem) {
                if remove_managed_host_desktop(
                    &paths.applications_dir,
                    &paths.icons_dir,
                    &clean_id,
                )? {
                    removed.push(clean_id);
                }
            }
        }
    }
    if !removed.is_empty() {
        refresh_desktop_db(&paths.applications_dir);
    }
    Ok(removed)
}

/// Launch an exported app headlessly from a host desktop menu (`archboat launch <app-id>`),
/// auto-starting the container if stopped and notifying + logging on any failure (`Change 6`).
pub fn launch_app(
    paths: &Paths,
    cfg: &Config,
    app_id: &str,
    prime_override: bool,
    extra_args: &[String],
    start_opts: &StartOptions,
) -> Result<()> {
    let res: Result<()> = (|| {
        let clean_id = sanitize_app_id(app_id)?;
        // Keep exported desktop IDs ahead of custom shortcuts.
        let _ = crate::lifecycle::start(paths, cfg, start_opts)?;
        let container = find_container_app_by_id(paths, cfg, &clean_id);
        match container {
            Ok(app) => {
                let spec = parse_exec_tokens(&app.entry.exec)?;
                let use_prime = prime_override || app.prime;
                let mut cmd = Vec::with_capacity(1 + spec.args.len() + extra_args.len());
                cmd.push(spec.program);
                cmd.extend(spec.args);
                cmd.extend(extra_args.iter().cloned());
                let code = exec_in_container(paths, cfg, use_prime, true, start_opts, &cmd)?;
                if code != 0 {
                    return Err(ArchBoatError::Environment(format!(
                        "container exec exited with status {code}"
                    )));
                }
            }
            Err(_) => {
                // Fall back to custom shortcut (safe argv, no shell).
                let state_app = load_launcher_state(paths)
                    .custom_apps
                    .into_iter()
                    .find(|a| a.id == clean_id);
                let Some(app) = state_app else {
                    return Err(ArchBoatError::Environment(format!(
                        "App '{clean_id}' not found in container '{}' or custom shortcuts",
                        cfg.container_name
                    )));
                };
                validate_custom_app(&app)?;
                let mut cmd = app.exec_argv.clone();
                cmd.extend(extra_args.iter().cloned());
                let use_prime = prime_override || app.prime;
                let code = exec_in_container(paths, cfg, use_prime, true, start_opts, &cmd)?;
                if code != 0 {
                    return Err(ArchBoatError::Environment(format!(
                        "container exec exited with status {code}"
                    )));
                }
            }
        }
        Ok(())
    })();

    if let Err(ref err) = res {
        notify_launch_failure(&paths.logs_dir, app_id, &err.to_string());
    } else {
        let _ = record_app_launch(paths, app_id);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_sanitize_app_id_restricts_to_safe_filename_chars() {
        assert_eq!(sanitize_app_id("firefox").unwrap(), "firefox");
        assert_eq!(sanitize_app_id("org.kde.kate").unwrap(), "org.kde.kate");
        assert_eq!(
            sanitize_app_id("org.kde.kate.desktop").unwrap(),
            "org.kde.kate"
        );

        let too_long = "a".repeat(65);
        for bad in [
            "", "../evil", "a/b", ".hidden", "-flag", &too_long, "my app", "app;rm",
        ] {
            assert!(sanitize_app_id(bad).is_err(), "expected '{bad}' to fail");
        }
    }

    #[test]
    fn test_rejects_newlines_and_nul_in_every_exported_field() {
        let valid = DesktopEntry {
            entry_type: "Application".to_string(),
            name: "Viewer".to_string(),
            exec: "/usr/bin/feh %F".to_string(),
            ..Default::default()
        };

        let mut cases = Vec::new();
        for mut_fn in [
            (|e: &mut DesktopEntry| e.name = "Bad\nExec=sh -c evil".to_string())
                as fn(&mut DesktopEntry),
            |e| e.generic_name = Some("App\rName".to_string()),
            |e| e.comment = Some("Comment\0Nul".to_string()),
            |e| e.exec = "/bin/true\nIcon=bad".to_string(),
            |e| e.icon = Some("icon\nName=Evil".to_string()),
            |e| e.categories = Some("Graphics;\nExec=evil".to_string()),
            |e| e.startup_wm_class = Some("cls\r".to_string()),
            |e| e.mime_type = Some("image/png;\0".to_string()),
        ] {
            let mut e = valid.clone();
            mut_fn(&mut e);
            cases.push(e);
        }

        for entry in cases {
            assert!(validate_desktop_entry(&entry).is_err());
        }
        assert!(parse_desktop_entry(
            "[Desktop Entry]\nType=Application\nName=Bad\0\nExec=/bin/true\n"
        )
        .is_err());
    }

    #[test]
    fn test_exec_parsing_handles_quotes_and_field_codes_without_sh() {
        let spec = parse_exec_tokens(r#""/usr/bin/my app" --flag=%U %i %c %k "arg two""#).unwrap();
        assert_eq!(spec.program, "/usr/bin/my app");
        assert_eq!(spec.args, vec!["--flag", "arg two"]);
    }

    #[test]
    fn test_render_host_desktop_sets_managed_marker_and_archboat_launch() {
        let entry = DesktopEntry {
            entry_type: "Application".to_string(),
            name: "Feh".to_string(),
            exec: "feh %F".to_string(),
            categories: Some("Graphics;".to_string()),
            ..Default::default()
        };
        let rendered = render_host_desktop_entry(
            "feh",
            &entry,
            Path::new("/usr/bin/archboat"),
            Some(Path::new("/home/user/.local/share/archboat/icons/feh.png")),
            false,
        )
        .unwrap();

        assert!(rendered.contains("Name=Feh (ArchBoat)\n"));
        assert!(rendered.contains("Exec=/usr/bin/archboat launch feh %U\n"));
        assert!(rendered.contains("X-ArchBoat-Managed=true\n"));
        assert!(rendered.contains("X-ArchBoat-AppId=feh\n"));
    }

    #[test]
    fn test_icon_path_rejects_symlinks_escaping_icon_roots() {
        assert_eq!(
            validate_container_icon_candidate("/usr/share/icons/hicolor/scalable/apps/feh.svg")
                .unwrap(),
            IconExt::Svg
        );
        assert_eq!(
            validate_container_icon_candidate("/usr/share/pixmaps/xournalpp.png").unwrap(),
            IconExt::Png
        );

        for bad in [
            "/etc/passwd",
            "/tmp/runtime/wayland-0",
            "/usr/share/icons/../../etc/shadow",
            "/usr/share/icons/app.exe",
            "relative/icon.png",
        ] {
            assert!(
                validate_container_icon_candidate(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn test_unexport_never_deletes_unmanaged_desktop_file() {
        let tmp = tempdir().unwrap();
        let apps = tmp.path().join("applications");
        let icons = tmp.path().join("icons");
        fs::create_dir_all(&apps).unwrap();
        fs::create_dir_all(&icons).unwrap();

        let unmanaged = apps.join("archboat-custom.desktop");
        fs::write(
            &unmanaged,
            "[Desktop Entry]\nType=Application\nName=Custom\nExec=/usr/bin/true\n",
        )
        .unwrap();
        let managed = apps.join("archboat-feh.desktop");
        fs::write(
            &managed,
            "[Desktop Entry]\nType=Application\nName=Feh (ArchBoat)\nExec=/usr/bin/archboat launch feh %U\nX-ArchBoat-Managed=true\n",
        )
        .unwrap();

        assert!(!remove_managed_host_desktop(&apps, &icons, "custom").unwrap());
        assert!(
            unmanaged.exists(),
            "unmanaged desktop file must not be deleted"
        );

        assert!(remove_managed_host_desktop(&apps, &icons, "feh").unwrap());
        assert!(!managed.exists(), "managed desktop file should be removed");
    }

    #[test]
    fn test_parse_batched_desktop_output_splits_records() {
        let out = "###PATH:/usr/share/applications/a.desktop\0[Desktop Entry]\nName=A\nExec=a\n\0###END###\0###PATH:/usr/share/applications/b.desktop\0[Desktop Entry]\nName=B\nExec=b\n\0###END###\0";
        let recs = parse_batched_desktop_output(out);
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].0, "/usr/share/applications/a.desktop");
        assert!(recs[0].1.contains("Name=A"));
        assert_eq!(recs[1].0, "/usr/share/applications/b.desktop");
        assert!(recs[1].1.contains("Exec=b"));
    }

    #[test]
    fn test_parse_batched_desktop_output_legacy_newline_format() {
        let out = "###PATH:/usr/share/applications/a.desktop\n[Desktop Entry]\nName=A\nExec=a\n###END###\n";
        let recs = parse_batched_desktop_output(out);
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].0, "/usr/share/applications/a.desktop");
    }

    #[test]
    fn test_custom_app_validation_allows_safe_argv_and_rejects_shelly_input() {
        let ok = CustomApp {
            id: "my-tool".into(),
            name: "My Tool".into(),
            exec_argv: vec!["/usr/bin/mytool".into(), "--flag".into(), "value".into()],
            icon: None,
            prime: false,
            launch_count: 0,
            last_used_epoch: 0,
        };
        assert!(validate_custom_app(&ok).is_ok());
        let flag = CustomApp { exec_argv: vec!["--help".into()], ..ok.clone() };
        assert!(validate_custom_app(&flag).is_err());

        let bad_newline = CustomApp {
            exec_argv: vec!["/usr/bin/tool".into(), "hi\nthere".into()],
            ..ok.clone()
        };
        assert!(validate_custom_app(&bad_newline).is_err());

        let bad_empty = CustomApp {
            exec_argv: vec![],
            ..ok.clone()
        };
        assert!(validate_custom_app(&bad_empty).is_err());

        let bad_prog = CustomApp {
            exec_argv: vec!["bad name;rm".into()],
            ..ok.clone()
        };
        assert!(validate_custom_app(&bad_prog).is_err());

        let bad_path = CustomApp {
            exec_argv: vec!["/usr/../bin/tool".into()],
            ..ok.clone()
        };
        assert!(validate_custom_app(&bad_path).is_err());
    }

    #[test]
    fn test_source_for_path_detects_flatpak_and_user() {
        assert_eq!(
            source_for_path("/var/lib/flatpak/exports/share/applications/org.a.desktop"),
            "flatpak"
        );
        assert_eq!(
            source_for_path("/home/dev/.local/share/applications/a.desktop"),
            "user"
        );
        assert_eq!(
            source_for_path("/usr/share/applications/a.desktop"),
            "system"
        );
    }

    #[test]
    fn test_usage_sort_orders_by_count_then_recency_then_name() {
        let mut apps = vec![
            ContainerApp {
                app_id: "b".into(),
                container_desktop_path: "/b.desktop".into(),
                entry: DesktopEntry {
                    entry_type: "Application".into(),
                    name: "Beta".into(),
                    exec: "b".into(),
                    ..Default::default()
                },
                exported: false,
                prime: false,
                icon_data_url: None,
                launch_count: 1,
                last_used_epoch: 10,
                source: "system".into(),
            },
            ContainerApp {
                app_id: "a".into(),
                container_desktop_path: "/a.desktop".into(),
                entry: DesktopEntry {
                    entry_type: "Application".into(),
                    name: "Alpha".into(),
                    exec: "a".into(),
                    ..Default::default()
                },
                exported: false,
                prime: false,
                icon_data_url: None,
                launch_count: 5,
                last_used_epoch: 1,
                source: "system".into(),
            },
            ContainerApp {
                app_id: "c".into(),
                container_desktop_path: "/c.desktop".into(),
                entry: DesktopEntry {
                    entry_type: "Application".into(),
                    name: "Gamma".into(),
                    exec: "c".into(),
                    ..Default::default()
                },
                exported: false,
                prime: false,
                icon_data_url: None,
                launch_count: 1,
                last_used_epoch: 20,
                source: "system".into(),
            },
        ];
        sort_apps_by_usage(&mut apps);
        let ids: Vec<_> = apps.iter().map(|a| a.app_id.as_str()).collect();
        assert_eq!(ids, vec!["a", "c", "b"]);
    }

    #[test]
    fn test_write_host_desktop_safely_refuses_symlink_target() {
        use std::os::unix::fs::symlink;
        let tmp = tempdir().unwrap();
        let apps = tmp.path().join("applications");
        fs::create_dir_all(&apps).unwrap();
        let secret = tmp.path().join("secret.txt");
        fs::write(&secret, "do-not-overwrite").unwrap();

        let evil_link = apps.join("archboat-evil.desktop");
        symlink(&secret, &evil_link).unwrap();

        assert!(write_host_desktop_safely(&apps, "evil", "[Desktop Entry]\n").is_err());
        assert_eq!(fs::read_to_string(&secret).unwrap(), "do-not-overwrite");

        let ok = write_host_desktop_safely(&apps, "good", "[Desktop Entry]\n").unwrap();
        assert_eq!(fs::read_to_string(&ok).unwrap(), "[Desktop Entry]\n");
    }
}
