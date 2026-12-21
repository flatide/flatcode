use std::ffi::OsString;
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Language {
    ProperTee,
    Json,
    Python,
    Bash,
    Tcsh,
    Csh,
    Plain,
}

fn bash_shebang(source: &str) -> bool {
    fn basename(word: &str) -> Option<&str> {
        Path::new(word).file_name()?.to_str()
    }
    let Some(tail) = source.strip_prefix("#!") else {
        return false;
    };
    let first = tail.split(['\r', '\n']).next().unwrap_or_default();
    let mut words = first.split_ascii_whitespace();
    match words.next().and_then(basename) {
        Some("env") => words.find(|w| *w != "-S" && *w != "--").and_then(basename) == Some("bash"),
        command => command == Some("bash"),
    }
}

impl Language {
    // Picker order also defines the number keys. None restores detection.
    pub const CHOICES: [Option<Self>; 8] = [
        None,
        Some(Self::ProperTee),
        Some(Self::Json),
        Some(Self::Python),
        Some(Self::Bash),
        Some(Self::Tcsh),
        Some(Self::Csh),
        Some(Self::Plain),
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::ProperTee => "ProperTee",
            Self::Json => "JSON",
            Self::Python => "Python",
            Self::Bash => "Bash",
            Self::Tcsh => "tcsh",
            Self::Csh => "csh",
            Self::Plain => "Plain Text",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::ProperTee => "tee",
            Self::Json => "json",
            Self::Python => "py",
            Self::Bash => "sh",
            Self::Tcsh => "tcsh",
            Self::Csh => "csh",
            Self::Plain => "txt",
        }
    }

    pub fn of(path: Option<&Path>) -> Self {
        let Some(ext) = path.and_then(Path::extension) else {
            return match path.and_then(Path::file_name).and_then(|s| s.to_str()) {
                Some(
                    ".bashrc" | ".bash_profile" | ".bash_login" | ".bash_logout" | ".bash_aliases",
                ) => Self::Bash,
                _ => Self::Plain,
            };
        };
        [
            ("tee", Self::ProperTee),
            ("json", Self::Json),
            ("py", Self::Python),
            ("sh", Self::Bash),
            ("bash", Self::Bash),
            ("tcsh", Self::Tcsh),
            ("tsh", Self::Tcsh),
            ("csh", Self::Csh),
        ]
        .into_iter()
        .find_map(|(suffix, kind)| ext.eq_ignore_ascii_case(suffix).then_some(kind))
        .unwrap_or(Self::Plain)
    }

    pub fn detect(path: Option<&Path>, source: &str) -> Self {
        let kind = Self::of(path);
        // Inspect the interpreter name, never execute commands from a shebang.
        if kind == Self::Plain
            && path.is_some_and(|p| p.extension().is_none())
            && bash_shebang(source)
        {
            Self::Bash
        } else {
            kind
        }
    }

    pub fn is_script(self) -> bool {
        matches!(self, Self::Python | Self::Bash | Self::Tcsh | Self::Csh)
    }

    pub fn interpreter(self) -> OsString {
        let (key, fallback) = match self {
            Self::Python => (
                "FLATCODE_PYTHON",
                if cfg!(windows) { "python" } else { "python3" },
            ),
            Self::Bash => ("FLATCODE_BASH", "bash"),
            Self::Tcsh => ("FLATCODE_TCSH", "tcsh"),
            Self::Csh => ("FLATCODE_CSH", "csh"),
            _ => unreachable!("ProperTee runtime selection is independent"),
        };
        let command = std::env::var_os(key)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback.into());
        // Resolve a relative virtualenv path before changing the script's cwd.
        // Canonicalizing a Python symlink would lose the virtualenv.
        if Path::new(&command).components().count() > 1 {
            if let Ok(path) = std::path::absolute(&command) {
                return path.into_os_string();
            }
        }
        command
    }
}
