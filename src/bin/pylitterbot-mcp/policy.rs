//! Permissions belong to the trusted host. Tool arguments cannot grant access.
use std::{
    collections::HashSet,
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::catalog::{TOOLS, Tool};

const LIFETIME: Duration = Duration::from_secs(90);
const APPROVAL_ERROR: &str = "Cannot verify private approval. No command sent.";

#[derive(Default)]
pub struct Policy {
    reads: Option<HashSet<String>>,
    writes: HashSet<String>,
    directory: Option<PathBuf>,
    pending: Option<Pending>,
}

pub enum Decision {
    Preview(Value),
    Approved(Instant),
}

struct Pending {
    expires: Instant,
    wall_deadline: chrono::DateTime<Utc>,
    preview: Value,
    bytes: Vec<u8>,
    request: PathBuf,
    approved: PathBuf,
}

impl Drop for Pending {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.request);
        let _ = fs::remove_file(&self.approved);
    }
}

fn list(key: &str, read: bool) -> io::Result<Option<HashSet<String>>> {
    let Some(raw) = env::var_os(key) else {
        return Ok(None);
    };
    let invalid = || io::Error::other(format!("Invalid {key} allowlist"));
    let raw = raw.to_str().ok_or_else(invalid)?;
    let mut result = HashSet::new();
    for name in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if !TOOLS
            .iter()
            .any(|t| t.name == name && t.read_only() == read)
        {
            return Err(invalid());
        }
        result.insert(name.to_owned());
    }
    Ok(Some(result))
}

#[cfg(unix)]
fn private_dir(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    dir.is_absolute()
        && fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.mode() & 0o777 == 0o700)
}

// On platforms without Unix modes, keep writes disabled until we can verify ACLs.
#[cfg(not(unix))]
fn private_dir(_: &Path) -> bool {
    false
}

#[cfg(unix)]
fn private_file(dir: &Path, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).is_ok_and(|m| {
        m.is_file()
            && m.nlink() == 1
            && m.mode() & 0o777 == 0o600
            && fs::symlink_metadata(dir).is_ok_and(|d| d.uid() == m.uid())
    })
}

#[cfg(not(unix))]
fn private_file(_: &Path, _: &Path) -> bool {
    false
}

// Escape control and directional characters even in strings returned by the cloud.
fn approval_json(value: &Value) -> Vec<u8> {
    let mut out = String::new();
    for c in serde_json::to_string_pretty(value)
        .expect("JSON value")
        .encode_utf16()
    {
        if (32..127).contains(&c) || c == 10 {
            out.push(c as u8 as char);
        } else {
            out.push_str(&format!("\\u{c:04x}"));
        }
    }
    out.push('\n');
    out.into_bytes()
}

impl Policy {
    #[cfg(all(test, unix))]
    pub fn testing(dir: &Path, writes: &[&str]) -> Self {
        Self {
            directory: Some(dir.to_owned()),
            writes: writes.iter().map(|s| s.to_string()).collect(),
            ..Self::default()
        }
    }

    pub fn from_env() -> io::Result<Self> {
        let reads = list("LITTER_ROBOT_READ_TOOLS", true)?;
        let writes = list("LITTER_ROBOT_WRITE_TOOLS", false)?.unwrap_or_default();
        let directory = env::var_os("LITTER_ROBOT_APPROVAL_DIR").map(PathBuf::from);
        if !writes.is_empty() && !directory.as_deref().is_some_and(private_dir) {
            return Err(io::Error::other(
                "Writes require a private absolute LITTER_ROBOT_APPROVAL_DIR (Unix mode 0700).",
            ));
        }
        Ok(Self {
            reads,
            writes,
            directory,
            pending: None,
        })
    }

    pub fn enables(&self, op: &str) -> bool {
        self.writes.contains(op)
    }
    pub fn allows(&self, tool: &Tool) -> bool {
        if tool.read_only() {
            self.reads
                .as_ref()
                .is_none_or(|names| names.contains(tool.name))
        } else {
            self.enables(tool.name)
                && self.directory.as_deref().is_some_and(private_dir)
                && match tool.name {
                    "clean_all_ready" => self.enables("start_cleaning"),
                    "sync_settings" => [
                        "set_wait_time",
                        "set_panel_lockout",
                        "set_sleep_mode",
                        "set_night_light",
                        "set_night_light_mode",
                        "set_night_light_brightness",
                    ]
                    .iter()
                    .any(|op| self.enables(op)),
                    _ => true,
                }
        }
    }

    // Only a file approved out of band can move a write from preview to dispatch.
    // The server is sequential. A grant is destroyed before the first command.
    pub fn decide(&mut self, plan: Value) -> Result<Decision, String> {
        let dir = self
            .directory
            .as_deref()
            .filter(|d| private_dir(d))
            .ok_or(APPROVAL_ERROR)?;
        let now = Instant::now();
        if let Some(current) = self.pending.as_ref()
            && now < current.expires
            && Utc::now() < current.wall_deadline
            && current.preview["plan"] == plan
        {
            if !current.approved.try_exists().map_err(|_| APPROVAL_ERROR)? {
                return Ok(Decision::Preview(current.preview.clone()));
            }
            let current = self.pending.take().expect("matched pending request");
            if current.request.try_exists().map_err(|_| APPROVAL_ERROR)?
                || !private_file(dir, &current.approved)
            {
                return Err(APPROVAL_ERROR.into());
            }
            let mut actual = Vec::new();
            fs::File::open(&current.approved)
                .and_then(|f| {
                    f.take(current.bytes.len() as u64 + 1)
                        .read_to_end(&mut actual)
                })
                .map_err(|_| APPROVAL_ERROR)?;
            if actual != current.bytes
                || Instant::now() >= current.expires
                || Utc::now() >= current.wall_deadline
            {
                return Err(APPROVAL_ERROR.into());
            }
            fs::remove_file(&current.approved).map_err(|_| APPROVAL_ERROR)?;
            return Ok(Decision::Approved(current.expires));
        }
        self.pending = None;
        let id = Uuid::new_v4().to_string();
        let wall_deadline = Utc::now() + LIFETIME;
        let preview = json!({"status":"approval_required","request_id":id,
            "expires_at": wall_deadline.to_rfc3339(),
            "plan": plan,
            "message":"No command sent. A human must review the private request and approve outside MCP, then repeat the identical call."});
        let pending = Pending {
            bytes: approval_json(&preview),
            preview,
            expires: now + LIFETIME,
            wall_deadline,
            request: dir.join(format!("{id}.request.json")),
            approved: dir.join(format!("{id}.approved.json")),
        };
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&pending.request).map_err(|_| APPROVAL_ERROR)?;
        if !private_file(dir, &pending.request) {
            return Err(APPROVAL_ERROR.into());
        }
        file.write_all(&pending.bytes).map_err(|_| APPROVAL_ERROR)?;
        let result = Decision::Preview(pending.preview.clone());
        self.pending = Some(pending);
        Ok(result)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn approvals_are_bound_to_one_exact_fresh_plan_and_private_files() {
        let dir = env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let mut p = Policy {
            directory: Some(dir.clone()),
            ..Policy::default()
        };
        let plan =
            json!({"account":"test","tool":"set_volume","args":{"volume":50},"id":"A\u{202e}B"});
        let preview = |p: &mut Policy, plan: &Value| {
            let Decision::Preview(v) = p.decide(plan.clone()).unwrap() else {
                panic!("unexpected write")
            };
            v["request_id"].as_str().unwrap().to_owned()
        };
        let approve = |p: &Policy| {
            let x = p.pending.as_ref().unwrap();
            assert!(x.bytes.is_ascii());
            fs::rename(&x.request, &x.approved).unwrap();
        };
        let first = preview(&mut p, &plan);
        assert_eq!(preview(&mut p, &plan), first);
        approve(&p);
        let mut other = plan.clone();
        other["args"]["volume"] = json!(20);
        assert_ne!(preview(&mut p, &other), first);
        approve(&p);
        assert!(matches!(
            p.decide(other.clone()).unwrap(),
            Decision::Approved(_)
        ));
        preview(&mut p, &other);
        approve(&p);
        p.pending.as_mut().unwrap().expires = Instant::now();
        preview(&mut p, &other);
        approve(&p);
        fs::write(&p.pending.as_ref().unwrap().approved, b"changed").unwrap();
        assert!(p.decide(other.clone()).is_err());
        preview(&mut p, &other);
        approve(&p);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(p.decide(other).is_err());
        drop(p);
        fs::remove_dir(dir).unwrap();
    }
}
