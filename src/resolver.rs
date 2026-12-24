use propertee_core::ast::Import;
use propertee_core::module::ModuleRequest;
use std::path::Path;
use std::sync::Arc;

#[cfg(windows)]
pub use native::FileModuleResolver;
#[cfg(unix)]
pub use propertee_cli::file_module_resolver::FileModuleResolver;

// The editor can open a module without knowing its entry script. Match the
// language server's choice of one root for all declarations in that file.
pub struct DocumentImports {
    pub resolver: Arc<FileModuleResolver>,
    imports: Vec<Import>,
}

impl DocumentImports {
    pub fn new(path: &Path, imports: Vec<Import>) -> Option<Self> {
        if imports.is_empty() {
            return None;
        }
        let path = crate::file::path_key(path);
        let requests: Vec<_> = imports
            .iter()
            .filter_map(|i| ModuleRequest::of(i).ok())
            .collect();
        #[cfg(unix)]
        let resolver = propertee_cli::imports::resolver_of(&path, &requests)?;
        #[cfg(windows)]
        let resolver = native::resolver_of(&path, &requests)?;
        Some(Self {
            resolver: Arc::new(resolver),
            imports,
        })
    }

    // A nested error's line belongs to the module. In the current tab, select
    // the import that led there, just as the ProperTee language server does.
    pub fn position_for(&self, source: &str) -> Option<(u32, u32)> {
        let import = self.imports.iter().find(|import| {
            propertee_cli::imports::reached(std::slice::from_ref(import), self.resolver.as_ref())
                .iter()
                .any(|module| module.source_id == source)
        })?;
        Some((import.span.line, import.span.col))
    }
}

// ProperTee CLI 0.13 normalizes the module root by prepending '/', which
// breaks drive letters. Keep editor lookups and the engine on the same root.
#[cfg(any(windows, test))]
mod native {
    use crate::file::path_key;
    use propertee_core::module::{ModuleRequest, ModuleResolver, ModuleSource, ResolveError};
    use std::fs;
    use std::path::{Path, PathBuf};

    pub struct FileModuleResolver {
        root: PathBuf,
    }

    impl FileModuleResolver {
        pub fn root(&self) -> &Path {
            &self.root
        }

        pub fn new(root: impl AsRef<Path>) -> Result<Self, String> {
            let root = std::env::current_dir()
                .and_then(|cwd| cwd.join(root).canonicalize())
                .map_err(|e| format!("Cannot open module root: {e}"))?;
            if !root.is_dir() {
                return Err(format!(
                    "Module root is not a directory: {}",
                    root.display()
                ));
            }
            Ok(Self { root })
        }
    }

    // Mirror imports::resolver_of with native Windows paths. Only valid module
    // names can lead to a parent, and a tie always keeps the nearer root.
    pub fn resolver_of(path: &Path, requests: &[ModuleRequest]) -> Option<FileModuleResolver> {
        use propertee_core::parser::{pieces, PieceKind};
        let identifier = |s: &str| matches!(pieces(s).as_slice(), [token] if token.kind == PieceKind::Identifier);
        let parent = path.parent()?;
        let mut best = FileModuleResolver::new(parent).ok()?;
        let name = path.file_name()?.to_str()?.strip_suffix(".tee");
        let stem = name.map(|s| match s.rsplit_once('.') {
            Some((base, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => base,
            _ => s,
        });
        if !stem.is_some_and(identifier) {
            return Some(best);
        }
        let score = |r: &FileModuleResolver| {
            requests
                .iter()
                .filter(|q| matches!(r.resolve(q), Ok(Some(_))))
                .count()
        };
        let mut most = score(&best);
        for dir in parent.ancestors() {
            if most == requests.len()
                || !dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(identifier)
            {
                break;
            }
            let Some(up) = dir.parent().and_then(|p| FileModuleResolver::new(p).ok()) else {
                break;
            };
            let count = score(&up);
            if count > most {
                (best, most) = (up, count);
            }
        }
        Some(best)
    }

    impl ModuleResolver for FileModuleResolver {
        fn resolve(&self, request: &ModuleRequest) -> Result<Option<ModuleSource>, ResolveError> {
            let error = |detail: &str| {
                ResolveError::Resolution(format!("Module '{}' {detail}", request.display_name()))
            };
            let missing = || error("was not found");
            let mut parts = request.module_id.split('.');
            let base = parts.next_back().ok_or_else(missing)?;
            if request.module_id.contains(['/', '\\', ':']) || base.is_empty() {
                return Err(missing());
            }
            let mut dir = self.root.clone();
            dir.extend(parts);
            let dir = dir.canonicalize().map_err(|_| missing())?;
            if !dir.starts_with(&self.root) {
                return Err(error("escapes module root"));
            }
            // Exact versions never fall back. An unpinned import prefers the
            // highest positive decimal version over the bare name.
            let mut version = request.version;
            if version.is_none() {
                let prefix = format!("{base}.");
                let entries = fs::read_dir(&dir).map_err(|_| missing())?;
                for entry in entries {
                    let name = entry.map_err(|_| missing())?.file_name();
                    let Some(digits) = name
                        .to_str()
                        .and_then(|s| s.strip_prefix(&prefix))
                        .and_then(|s| s.strip_suffix(".tee"))
                    else {
                        continue;
                    };
                    if !digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit()) {
                        version = version.max(digits.parse::<i32>().ok());
                    }
                }
            }
            let name = match version {
                Some(v) => format!("{base}.{v}.tee"),
                None => format!("{base}.tee"),
            };
            let path = dir.join(name).canonicalize().map_err(|_| missing())?;
            if !path.starts_with(&self.root) {
                return Err(error("escapes module root"));
            }
            if !path.is_file() {
                return Err(error("is not a regular file"));
            }
            let source =
                fs::read_to_string(&path).map_err(|e| error(&format!("cannot be read: {e}")))?;
            Ok(Some(ModuleSource {
                module_id: request.module_id.clone(),
                version,
                source_id: path_key(&path).to_string_lossy().into_owned(),
                source,
            }))
        }
    }

    #[test]
    fn native_lookup_infers_one_root_only_for_importable_module_paths() {
        let scratch = crate::tests::Scratch::new();
        let root = scratch.path("project");
        let dir = root.join("lib");
        fs::create_dir_all(&dir).unwrap();
        fs::write(root.join("state.tee"), "shared").unwrap();
        fs::write(dir.join("state.tee"), "local").unwrap();
        fs::write(dir.join("math.tee"), "math").unwrap();
        let requests = ["state", "lib.math"].map(|name| ModuleRequest {
            module_id: name.to_owned(),
            version: None,
        });
        let lookup = |file: &str, count| {
            let resolver = resolver_of(&dir.join(file), &requests[..count]).unwrap();
            path_key(resolver.root())
        };
        assert_eq!(lookup("report.2.tee", 2), path_key(&root));
        assert_eq!(lookup("report.tee", 1), path_key(&dir));
        assert_eq!(lookup("not-a-module.tee", 2), path_key(&dir));
    }

    #[test]
    fn native_imports_resolve_versions_under_a_unicode_root() {
        let scratch = crate::tests::Scratch::new();
        let root = scratch.path("모듈 경로");
        let dir = root.join("lib");
        fs::create_dir_all(&dir).unwrap();
        for name in ["util", "util.2", "util.10", "util.011"] {
            fs::write(dir.join(format!("{name}.tee")), name).unwrap();
        }
        let resolver = FileModuleResolver::new(&root).unwrap();
        let resolve = |version| {
            resolver.resolve(&ModuleRequest {
                module_id: "lib.util".into(),
                version,
            })
        };
        let latest = resolve(None).unwrap().unwrap();
        assert_eq!(latest.source, "util.10");
        assert_eq!(
            latest.source_id,
            path_key(&dir.join("util.10.tee")).to_string_lossy()
        );
        assert_eq!(resolve(Some(2)).unwrap().unwrap().source, "util.2");
        assert!(resolve(Some(1)).is_err());
    }
}
