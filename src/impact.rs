//! Startup impact from the boot trace Windows writes after each logon, rated as
//! Taskmgr.exe does it. The folder is readable by administrators only.

use crate::lang::tr;
use crate::system;

struct Traced {
    pid: u32,
    parent: u32,
    path: String,
    cpu_ms: f64,
    disk_mb: f64,
}

#[derive(Default)]
pub struct Trace(Vec<Traced>);

/// Text of one child element, without a CDATA wrapper.
fn element<'a>(block: &'a str, name: &str) -> Option<&'a str> {
    let start = block.find(&format!("<{name}"))?;
    let body = &block[start..];
    let body = &body[body.find('>')? + 1..];
    let text = body[..body.find(&format!("</{name}>"))?].trim();
    Some(text.strip_prefix("<![CDATA[").and_then(|t| t.strip_suffix("]]>")).unwrap_or(text))
}

fn parse(text: &str) -> Vec<Traced> {
    text.split("<Process ")
        .skip(1)
        .filter_map(|block| {
            let block = block.split("</Process>").next()?;
            let pid = block.split("PID=\"").nth(1)?.split('"').next()?.parse().ok()?;
            let number = |name: &str| element(block, name).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
            let command = element(block, "CommandLine").unwrap_or_default().replace("&quot;", "\"").replace("&amp;", "&");
            Some(Traced {
                pid,
                parent: element(block, "ParentPID").and_then(|v| v.parse().ok()).unwrap_or(0),
                path: system::command_path(&command).to_lowercase(),
                cpu_ms: number("CpuUsage") / 1000.0,
                disk_mb: number("DiskUsage") / 1_048_576.0,
            })
        })
        .collect()
}

fn decode(data: &[u8]) -> String {
    match data {
        [0xFF, 0xFE, rest @ ..] => {
            let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        }
        _ => String::from_utf8_lossy(data).into_owned(),
    }
}

impl Trace {
    /// The newest trace of the current user, empty when not readable.
    pub fn load() -> Trace {
        let root = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        let folder = std::path::Path::new(&root).join("System32\\wdi\\LogFiles\\StartupInfo");
        let Some(user) = system::user_sid() else { return Trace::default() };
        let newest = std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&user))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .max_by_key(|e| e.0);
        let data = newest.and_then(|(_, path)| std::fs::read(path).ok()).unwrap_or_default();
        Trace(parse(&decode(&data)))
    }

    /// Text and sort rank for a startup entry that runs `path`.
    pub fn rate(&self, path: &str, enabled: bool) -> (&'static str, u8) {
        let path = path.to_lowercase();
        let mut family: Vec<u32> = self.0.iter().filter(|t| t.path == path).map(|t| t.pid).collect();
        if family.is_empty() {
            return if enabled { (tr("Not measured"), 0) } else { (tr("None"), 1) };
        }
        // Children count towards the entry that started them.
        let mut next = 0;
        while next < family.len() {
            let parent = family[next];
            next += 1;
            for t in &self.0 {
                if t.parent == parent && !family.contains(&t.pid) {
                    family.push(t.pid);
                }
            }
        }
        let (cpu, disk) = self
            .0
            .iter()
            .filter(|t| family.contains(&t.pid))
            .fold((0.0, 0.0), |sum, t| (sum.0 + t.cpu_ms, sum.1 + t.disk_mb));
        if cpu > 1000.0 || disk > 3.0 {
            (tr("impact|High"), 4)
        } else if cpu < 300.0 && disk < 0.2919921875 {
            (tr("impact|Low"), 2)
        } else {
            (tr("impact|Medium"), 3)
        }
    }
}
