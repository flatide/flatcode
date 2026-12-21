#[cfg(windows)]
pub use native::FileModuleResolver;
#[cfg(unix)]
pub use propertee_cli::file_module_resolver::FileModuleResolver;

// ProperTee CLI 0.11 normalizes the module root by prepending '/', which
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
