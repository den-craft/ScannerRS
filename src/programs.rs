use crate::wide;
use std::path::{Component, Path, PathBuf};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Registry::*;
use windows::core::{PCWSTR, PWSTR};

const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

#[derive(Clone, Debug)]
pub struct Program {
    pub name: String,
    pub publisher: String,
    pub location: PathBuf,
    pub command: Launch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub exe: PathBuf,
    pub arguments: String,
}

struct Key(HKEY);

impl Key {
    fn open(root: HKEY, path: &[u16], flags: REG_SAM_FLAGS) -> Option<Self> {
        let mut result = HKEY::default();
        (unsafe { RegOpenKeyExW(root, PCWSTR(path.as_ptr()), Some(0), flags, &mut result) })
            .is_ok()
            .then_some(Self(result))
    }

    fn value(
        &self,
        name: &str,
        flags: REG_ROUTINE_FLAGS,
        buffer: Option<&mut [u8]>,
        len: &mut u32,
    ) -> bool {
        unsafe {
            RegGetValueW(
                self.0,
                None,
                PCWSTR(wide(name).as_ptr()),
                flags,
                None,
                buffer.map(|buf| buf.as_mut_ptr().cast()),
                Some(len),
            )
        }
        .is_ok()
    }

    fn text(&self, name: &str) -> Option<String> {
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
        let mut len = 0;
        if !self.value(name, flags, None, &mut len) || !(2..=65536).contains(&len) {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if !self.value(name, flags, Some(&mut buf), &mut len) {
            return None;
        }
        let units: Vec<_> = buf[..len as usize]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .take_while(|unit| *unit != 0)
            .collect();
        let value = String::from_utf16_lossy(&units).trim().to_owned();
        (!value.is_empty()).then_some(value)
    }

    fn dword(&self, name: &str) -> Option<u32> {
        let mut bytes = [0; 4];
        let mut len = 4;
        self.value(name, RRF_RT_REG_DWORD, Some(&mut bytes), &mut len)
            .then(|| u32::from_le_bytes(bytes))
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

pub fn load() -> Vec<Program> {
    let path = wide(KEY);
    let mut list = Vec::<Program>::new();
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let Some(root) = Key::open(hive, &path, KEY_READ | view) else {
                continue;
            };
            for i in 0.. {
                let mut name = [0; 256];
                let mut len = name.len() as u32;
                if unsafe {
                    RegEnumKeyExW(
                        root.0,
                        i,
                        Some(PWSTR(name.as_mut_ptr())),
                        &mut len,
                        None,
                        None,
                        None,
                        None,
                    )
                }
                .is_err()
                {
                    break;
                }
                let Some(key) = Key::open(root.0, &name, KEY_READ | view) else {
                    continue;
                };
                if let Some(program) = read(&key)
                    && !list.iter().any(|other| {
                        other.command == program.command && other.location == program.location
                    })
                {
                    list.push(program);
                }
            }
        }
    }
    list.sort_by_key(|a| a.name.to_lowercase());
    list
}

fn read(key: &Key) -> Option<Program> {
    if key.dword("SystemComponent") == Some(1) || key.text("ParentKeyName").is_some() {
        return None;
    }
    let name = key.text("DisplayName")?;
    let command = parse(&key.text("UninstallString")?)?;
    let location = key
        .text("InstallLocation")
        .and_then(|location| local_path(location.trim_matches('"')))
        .or_else(|| {
            let icon = key.text("DisplayIcon")?;
            let icon = icon
                .rsplit_once(',')
                .filter(|(_, suffix)| suffix.trim().parse::<i32>().is_ok())
                .map_or(icon.as_str(), |(path, _)| path);
            let path = local_path(icon.trim().trim_matches('"'))?;
            path.is_file()
                .then(|| path.parent().map(Path::to_owned))
                .flatten()
        })
        .or_else(|| {
            let candidate = command.exe.parent()?;
            let file = command.exe.file_stem()?.to_str()?.to_ascii_lowercase();
            if !file.starts_with("unins") && !file.starts_with("uninst") {
                return None;
            }
            Some(candidate.to_owned())
        })?;
    if generic(&location) || !location.is_dir() {
        return None;
    }
    Some(Program {
        name,
        location,
        command,
        publisher: key.text("Publisher").unwrap_or_default(),
    })
}

fn local_path(text: &str) -> Option<PathBuf> {
    let path = PathBuf::from(text.trim());
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return None;
    }
    Some(path)
}

fn folded(path: &Path) -> PathBuf {
    let string = path.to_string_lossy().replace('/', "\\");
    PathBuf::from(
        string
            .strip_prefix(r"\\?\")
            .unwrap_or(&string)
            .to_lowercase(),
    )
}

fn generic(path: &Path) -> bool {
    let path = folded(path);
    let Some(parent) = path.parent() else {
        return true;
    };
    for var in [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "SystemRoot",
    ] {
        if let Some(root) = std::env::var_os(var).map(PathBuf::from) {
            let root = folded(&root);
            if path == root
                || (var == "SystemRoot" && path.starts_with(&root))
                || (var == "USERPROFILE" && root.parent() == Some(path.as_path()))
            {
                return true;
            }
        }
    }
    parent.parent().is_none() && path.file_name().is_some_and(|name| name == "users")
}

pub fn matches(programs: &[Program], selected: &Path) -> Vec<usize> {
    let path = folded(selected);
    let mut matches = Vec::new();
    let mut depth = 0;
    for (index, program) in programs.iter().enumerate() {
        let root = folded(&program.location);
        if !path.starts_with(&root) {
            continue;
        }
        let count = root.components().count();
        if count > depth {
            matches.clear();
            depth = count;
        }
        if count == depth {
            matches.push(index);
        }
    }
    matches
}

fn expand(value: &str) -> Option<String> {
    let source = wide(value);
    let len = unsafe { ExpandEnvironmentStringsW(PCWSTR(source.as_ptr()), None) };
    if len == 0 || len > 32768 {
        return None;
    }
    let mut buf = vec![0; len as usize];
    let actual = unsafe { ExpandEnvironmentStringsW(PCWSTR(source.as_ptr()), Some(&mut buf)) };
    if actual == 0 || actual > len {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..actual as usize - 1]))
}

pub fn parse(value: &str) -> Option<Launch> {
    let expanded = expand(value)?;
    let value = expanded.trim();
    let (binary, arguments) = if let Some(quoted) = value.strip_prefix('"') {
        quoted.split_once('"')?
    } else {
        let token = value.split_whitespace().next()?;
        if token.eq_ignore_ascii_case("msiexec") || token.eq_ignore_ascii_case("msiexec.exe") {
            (token, &value[token.len()..])
        } else {
            let end = value
                .to_ascii_lowercase()
                .match_indices(".exe")
                .map(|(i, _)| i + 4)
                .find(|i| value[*i..].is_empty() || value[*i..].starts_with(char::is_whitespace))?;
            (&value[..end], &value[end..])
        }
    };
    let is_msi = binary.eq_ignore_ascii_case("msiexec")
        || binary.eq_ignore_ascii_case("msiexec.exe")
        || Path::new(binary)
            .file_name()
            .is_some_and(|file| file.eq_ignore_ascii_case("msiexec.exe"));
    if is_msi {
        let command = arguments.trim();
        let prefix = command.get(..2)?.to_ascii_lowercase();
        if !["/x", "/i", "-x", "-i"].contains(&prefix.as_str()) {
            return None;
        }
        let guid = command.get(2..)?.trim().trim_matches('"');
        if !valid_guid(guid) {
            return None;
        }
        let exe = PathBuf::from(std::env::var_os("SystemRoot")?).join(r"System32\msiexec.exe");
        return Some(Launch {
            exe,
            arguments: format!("/x {guid}"),
        });
    }
    let exe = local_path(binary)?;
    if !exe
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        || !exe.is_file()
    {
        return None;
    }
    let arguments = arguments.trim();
    if arguments.split_whitespace().any(|arg| {
        matches!(
            arg.trim_matches('"').to_ascii_lowercase().as_str(),
            "/s" | "/silent"
                | "/verysilent"
                | "/quiet"
                | "/qn"
                | "-silent"
                | "--silent"
                | "--quiet"
        )
    }) {
        return None;
    }
    Some(Launch {
        exe,
        arguments: arguments.into(),
    })
}

fn valid_guid(guid: &str) -> bool {
    let Some(value) = guid.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return false;
    };
    let groups: Vec<_> = value.split('-').collect();
    groups.len() == 5
        && groups
            .into_iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(p, len)| p.len() == len && p.bytes().all(|ch| ch.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn converts_msi_maintenance_to_interactive_uninstall() {
        let guid = "{11111111-2222-3333-4444-ABCDEF012345}";
        let command = parse(&format!("MsiExec.exe /I{guid}")).unwrap();
        assert_eq!(command.arguments, format!("/x {guid}"));
        assert!(parse(&format!("MsiExec.exe /X{guid} /quiet")).is_none());
    }
    #[test]
    fn detects_specific_folder_boundary() {
        let app = Program {
            name: "App".into(),
            publisher: String::new(),
            location: r"C:\Apps\App".into(),
            command: Launch {
                exe: PathBuf::new(),
                arguments: String::new(),
            },
        };
        assert_eq!(
            matches(std::slice::from_ref(&app), Path::new(r"c:\APPS\App\bin")),
            vec![0]
        );
        assert!(matches(&[app], Path::new(r"C:\Apps\AppTwo")).is_empty());
    }
}
