use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionKind {
    Wayland,
    TtyShell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionTarget {
    pub key: String,
    pub label: String,
    pub kind: SessionKind,
    pub cmd: Vec<String>,
    pub env: Vec<String>,
    pub desktop_entry: Option<String>,
}

pub fn unescape_desktop_string(val: &str) -> String {
    if !val.contains('\\') {
        return val.to_string();
    }
    let mut out = String::with_capacity(val.len());
    let mut escaped = false;
    for ch in val.chars() {
        if escaped {
            match ch {
                's' => out.push(' '),
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '\\' => out.push('\\'),
                other => out.push(other),
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn tokenize_desktop_exec(exec_value: &str) -> Vec<String> {
    let expanded = unescape_desktop_string(exec_value);
    let trimmed = expanded.trim();
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut in_space = true;
    let mut escaped = false;

    for ch in trimmed.chars() {
        if in_quotes {
            if escaped {
                cur.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            } else {
                cur.push(ch);
            }
            continue;
        }

        if ch.is_whitespace() {
            if !in_space {
                tokens.push(std::mem::take(&mut cur));
                in_space = true;
            }
            continue;
        }

        in_space = false;
        if ch == '"' {
            in_quotes = true;
        } else {
            cur.push(ch);
        }
    }

    if !cur.is_empty() || !in_space {
        tokens.push(cur);
    }

    let mut cleaned = Vec::with_capacity(tokens.len());
    for tok in tokens {
        let bytes = tok.as_bytes();
        if bytes.len() == 2 && bytes[0] == b'%' && b"fFuUdDnNickvm".contains(&bytes[1]) {
            continue;
        }
        cleaned.push(tok.replace("%%", "%"));
    }
    cleaned
}

const SYSTEMD_CAT_PATH: &str = "/run/current-system/sw/bin/systemd-cat";

pub fn shell_quote_arg(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            matches!(
                b,
                b'A'..=b'Z'
                    | b'a'..=b'z'
                    | b'0'..=b'9'
                    | b'_'
                    | b'@'
                    | b'%'
                    | b'+'
                    | b'='
                    | b':'
                    | b','
                    | b'.'
                    | b'/'
                    | b'-'
            )
        })
    {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// greetd joins `start_session.cmd` with single spaces and runs `/bin/sh -c "...; exec <joined>"`
/// without quoting elements. Keep every token shell-safe and avoid nested `sh -c`.
pub fn wrap_wayland_quiet_cmd_with(raw_cmd: Vec<String>, systemd_cat: Option<&str>) -> Vec<String> {
    let quoted: Vec<String> = raw_cmd.iter().map(|a| shell_quote_arg(a)).collect();
    if let Some(cat) = systemd_cat {
        let mut wrapped = Vec::with_capacity(4 + quoted.len());
        wrapped.push(shell_quote_arg(cat));
        wrapped.push("-t".to_string());
        wrapped.push("wayland-session".to_string());
        wrapped.push("--".to_string());
        wrapped.extend(quoted);
        wrapped
    } else {
        let mut wrapped = Vec::with_capacity(quoted.len() + 2);
        wrapped.extend(quoted);
        wrapped.push(">/dev/null".to_string());
        wrapped.push("2>&1".to_string());
        wrapped
    }
}

pub fn wrap_wayland_quiet_cmd(raw_cmd: Vec<String>) -> Vec<String> {
    let cat = Path::new(SYSTEMD_CAT_PATH)
        .exists()
        .then_some(SYSTEMD_CAT_PATH);
    wrap_wayland_quiet_cmd_with(raw_cmd, cat)
}

pub fn load_wayland_desktop_session(
    desktop_file: &Path,
    key: Option<&str>,
    label: Option<&str>,
) -> Result<SessionTarget, String> {
    let raw = fs::read_to_string(desktop_file)
        .map_err(|e| format!("Failed reading {}: {e}", desktop_file.display()))?;
    let session_name = desktop_file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wayland");

    let mut in_desktop_entry = false;
    let mut found_section = false;
    let mut raw_exec = String::new();
    let mut raw_desktop_names = String::new();

    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            if in_desktop_entry {
                found_section = true;
            }
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "Exec" => raw_exec = v.trim().to_string(),
                "DesktopNames" => raw_desktop_names = v.trim().to_string(),
                _ => {}
            }
        }
    }

    if !found_section {
        return Err(format!("Missing [Desktop Entry] in {}", desktop_file.display()));
    }
    if raw_exec.is_empty() {
        return Err(format!("Missing Exec= in {}", desktop_file.display()));
    }

    let raw_cmd = tokenize_desktop_exec(&raw_exec);
    if raw_cmd.is_empty() {
        return Err(format!("Empty tokenized Exec= in {}", desktop_file.display()));
    }
    let cmd = wrap_wayland_quiet_cmd(raw_cmd);

    let desktop_names: String = raw_desktop_names
        .trim_matches(';')
        .split(';')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(":");

    let xdg_session_desktop = if session_name == "plasma" && desktop_names == "KDE" {
        "KDE"
    } else {
        session_name
    };

    let mut env = vec![
        "XDG_SESSION_TYPE=wayland".to_string(),
        format!("XDG_SESSION_DESKTOP={xdg_session_desktop}"),
        format!("DESKTOP_SESSION={session_name}"),
    ];
    if !desktop_names.is_empty() {
        env.push(format!("XDG_CURRENT_DESKTOP={desktop_names}"));
    }

    let eff_key = key.unwrap_or(session_name).to_string();
    let eff_label = label.or(key).unwrap_or(session_name).to_string();

    Ok(SessionTarget {
        key: eff_key,
        label: eff_label,
        kind: SessionKind::Wayland,
        cmd,
        env,
        desktop_entry: Some(desktop_file.to_string_lossy().into_owned()),
    })
}

pub fn make_nushell_target(shell_path: &str) -> SessionTarget {
    SessionTarget {
        key: "nushell".to_string(),
        label: "nushell".to_string(),
        kind: SessionKind::TtyShell,
        cmd: vec![shell_path.to_string(), "-l".to_string()],
        env: vec!["XDG_SESSION_TYPE=tty".to_string()],
        desktop_entry: None,
    }
}

#[derive(Debug)]
pub enum GreetdError {
    Auth(String),
    Other(String),
}

impl std::fmt::Display for GreetdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auth(msg) => write!(f, "auth_error: {msg}"),
            Self::Other(msg) => write!(f, "greetd error: {msg}"),
        }
    }
}

pub struct GreetdClient {
    stream: UnixStream,
}

impl GreetdClient {
    pub fn connect(sock_path: Option<&str>) -> Result<Self, GreetdError> {
        let env_sock;
        let path = match sock_path {
            Some(s) if !s.is_empty() => s,
            _ => {
                env_sock = std::env::var("GREETD_SOCK").unwrap_or_default();
                if env_sock.is_empty() {
                    return Err(GreetdError::Other("GREETD_SOCK is not set".to_string()));
                }
                env_sock.as_str()
            }
        };
        let stream = UnixStream::connect(path)
            .map_err(|e| GreetdError::Other(format!("connect {path}: {e}")))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
        Ok(Self { stream })
    }

    pub fn request(&mut self, payload: &Value) -> Result<Value, GreetdError> {
        let raw = serde_json::to_vec(payload)
            .map_err(|e| GreetdError::Other(format!("serialize: {e}")))?;
        let len_hdr = (raw.len() as u32).to_ne_bytes();
        self.stream
            .write_all(&len_hdr)
            .and_then(|_| self.stream.write_all(&raw))
            .map_err(|e| GreetdError::Other(format!("write: {e}")))?;

        let mut resp_hdr = [0u8; 4];
        self.stream
            .read_exact(&mut resp_hdr)
            .map_err(|e| GreetdError::Other(format!("read header: {e}")))?;
        let resp_len = u32::from_ne_bytes(resp_hdr) as usize;
        if resp_len > 4 * 1024 * 1024 {
            return Err(GreetdError::Other("oversized greetd reply".to_string()));
        }
        let mut resp_buf = vec![0u8; resp_len];
        self.stream
            .read_exact(&mut resp_buf)
            .map_err(|e| GreetdError::Other(format!("read body: {e}")))?;
        let resp: Value = serde_json::from_slice(&resp_buf)
            .map_err(|e| GreetdError::Other(format!("invalid json: {e}")))?;

        if resp.get("type").and_then(|v| v.as_str()) == Some("error") {
            let err_type = resp
                .get("error_type")
                .and_then(|v| v.as_str())
                .unwrap_or("error");
            let desc = resp
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown greetd error")
                .to_string();
            if err_type == "auth_error" {
                return Err(GreetdError::Auth(desc));
            }
            return Err(GreetdError::Other(format!("{err_type}: {desc}")));
        }
        Ok(resp)
    }

    pub fn cancel_session(&mut self) {
        let _ = self.request(&json!({ "type": "cancel_session" }));
    }

    pub fn authenticate_and_schedule(
        &mut self,
        username: &str,
        password: &str,
        target: &SessionTarget,
    ) -> Result<(), GreetdError> {
        let res = self.auth_inner(username, password, target);
        if res.is_err() {
            self.cancel_session();
        }
        res
    }

    fn auth_inner(
        &mut self,
        username: &str,
        password: &str,
        target: &SessionTarget,
    ) -> Result<(), GreetdError> {
        let mut password_used = false;
        let mut resp = self.request(&json!({
            "type": "create_session",
            "username": username,
        }))?;

        while resp.get("type").and_then(|v| v.as_str()) == Some("auth_message") {
            let msg_type = resp
                .get("auth_message_type")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let msg_text = resp
                .get("auth_message")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            match msg_type {
                "secret" => {
                    if password_used {
                        return Err(GreetdError::Auth(
                            "PAM requested secret twice".to_string(),
                        ));
                    }
                    password_used = true;
                    resp = self.request(&json!({
                        "type": "post_auth_message_response",
                        "response": password,
                    }))?;
                }
                "info" | "error" => {
                    resp = self.request(&json!({
                        "type": "post_auth_message_response",
                    }))?;
                }
                "visible" => {
                    return Err(GreetdError::Auth(format!(
                        "Unsupported visible prompt: {msg_text}"
                    )));
                }
                other => {
                    return Err(GreetdError::Other(format!(
                        "Unknown auth_message_type: {other}"
                    )));
                }
            }
        }

        if resp.get("type").and_then(|v| v.as_str()) != Some("success") {
            return Err(GreetdError::Other(format!(
                "Unexpected greetd state: {resp}"
            )));
        }

        let start_resp = self.request(&json!({
            "type": "start_session",
            "cmd": target.cmd,
            "env": target.env,
        }))?;
        if start_resp.get("type").and_then(|v| v.as_str()) != Some("success") {
            return Err(GreetdError::Other(format!(
                "start_session failed: {start_resp}"
            )));
        }
        Ok(())
    }
}

pub fn handoff_exit_outer_kmscon(oneshot_kmscon: bool) -> ! {
    unsafe {
        if !oneshot_kmscon {
            let ppid = libc::getppid();
            if ppid > 1 {
                let _ = libc::kill(ppid, libc::SIGTERM);
            }
        }
        libc::_exit(0);
    }
}
