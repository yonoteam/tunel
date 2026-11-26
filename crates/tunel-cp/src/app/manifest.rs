//! Reading `tunel-app.toml` into an [`AppSpec`].
//!
//! The device names an app by a path relative to a resident's working
//! directory. That path is interpreted by [`crate::read::resolve`], the one
//! function that reads device-supplied paths, and nowhere else here.
//!
//! A `writes` entry is checked for containment only when the manifest is read.
//! A resident that later replaces an entry, or creates a missing one, as a
//! symlink leading outside the folder is not caught. The race is accepted
//! because every resident on the host is inside the trust boundary.

use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

pub const MANIFEST_FILE: &str = "tunel-app.toml";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppKind {
    /// Files served from the folder; `entry` is the first page, relative to it.
    Static { entry: String },
    /// A command the daemon runs. `writes` are canonical absolute paths inside
    /// the folder when they exist, and `folder/<entry>` when they do not yet.
    Serve {
        command: Vec<String>,
        writes: Vec<PathBuf>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSpec {
    pub name: String,
    /// Canonical.
    pub folder: PathBuf,
    pub kind: AppKind,
    /// Loaded from a `tunel-app.toml`, including for a page beside one.
    pub from_manifest: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    NotAnApp,
    /// The error, naming the manifest field.
    Bad(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    name: String,
    #[serde(rename = "static")]
    static_app: Option<RawStatic>,
    serve: Option<RawServe>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStatic {
    entry: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawServe {
    command: Vec<String>,
    #[serde(default)]
    writes: Vec<String>,
}

pub fn load(root: &Path, requested: &str) -> Result<AppSpec, ManifestError> {
    let resolved = crate::read::resolve(root, requested)
        .map_err(|e| ManifestError::Bad(format!("path: {e}")))?;
    let meta = std::fs::metadata(&resolved).map_err(|_| ManifestError::NotAnApp)?;
    if meta.is_dir() {
        if !resolved.join(MANIFEST_FILE).is_file() {
            return Err(ManifestError::NotAnApp);
        }
        return from_manifest(&resolved);
    }
    if !meta.is_file() {
        return Err(ManifestError::NotAnApp);
    }
    let Some(folder) = resolved.parent() else {
        return Err(ManifestError::NotAnApp);
    };
    if folder.join(MANIFEST_FILE).is_file() {
        return from_manifest(folder);
    }
    let is_html = resolved
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
    let (Some(file_name), Some(stem)) = (
        resolved.file_name().and_then(|n| n.to_str()),
        resolved.file_stem().and_then(|n| n.to_str()),
    ) else {
        return Err(ManifestError::NotAnApp);
    };
    if !is_html {
        return Err(ManifestError::NotAnApp);
    }
    Ok(AppSpec {
        name: stem.to_string(),
        folder: folder.to_path_buf(),
        kind: AppKind::Static {
            entry: file_name.to_string(),
        },
        from_manifest: false,
    })
}

/// `folder` is canonical: it comes from `resolve`, which canonicalises.
fn from_manifest(folder: &Path) -> Result<AppSpec, ManifestError> {
    let text = std::fs::read_to_string(folder.join(MANIFEST_FILE))
        .map_err(|e| ManifestError::Bad(format!("{MANIFEST_FILE}: {e}")))?;
    let raw: RawManifest =
        toml::from_str(&text).map_err(|e| ManifestError::Bad(e.message().to_string()))?;
    let kind = match (raw.static_app, raw.serve) {
        (Some(_), Some(_)) => {
            return Err(bad(
                "[static] and [serve] are both present, only one may be",
            ))
        }
        (None, None) => return Err(bad("neither [static] nor [serve] is present")),
        (Some(s), None) => AppKind::Static {
            entry: static_entry(&s.entry)?,
        },
        (None, Some(s)) => serve_kind(folder, s)?,
    };
    Ok(AppSpec {
        name: raw.name,
        folder: folder.to_path_buf(),
        kind,
        from_manifest: true,
    })
}

fn bad(detail: &str) -> ManifestError {
    ManifestError::Bad(detail.to_string())
}

/// Accepts only normal components and `.`, so the entry's text cannot name a
/// path outside the folder.
fn plain_components(entry: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in Path::new(entry).components() {
        match c {
            Component::Normal(n) => out.push(n),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

fn static_entry(entry: &str) -> Result<String, ManifestError> {
    plain_components(entry)
        .and_then(|p| p.to_str().map(str::to_string))
        .ok_or_else(|| {
            ManifestError::Bad(format!(
                "static.entry: {entry} must be a path inside the folder"
            ))
        })
}

fn serve_kind(folder: &Path, serve: RawServe) -> Result<AppKind, ManifestError> {
    if serve.command.first().is_none_or(|c| c.is_empty()) {
        return Err(bad("serve.command: the command is empty"));
    }
    let mut writes = Vec::new();
    for entry in &serve.writes {
        let Some(rel) = plain_components(entry) else {
            return Err(ManifestError::Bad(format!(
                "writes: {entry} must be a relative path with no ..",
            )));
        };
        let joined = folder.join(rel);
        if std::fs::symlink_metadata(&joined).is_ok() {
            let canonical = joined.canonicalize().map_err(|_| {
                ManifestError::Bad(format!("writes: {entry} could not be resolved"))
            })?;
            if !canonical.starts_with(folder) {
                return Err(ManifestError::Bad(format!(
                    "writes: {entry} leads outside the folder"
                )));
            }
            writes.push(canonical);
        } else {
            // The entry does not exist yet. Its deepest existing ancestor must
            // canonicalise inside the folder, or a symlinked parent would place
            // the new entry outside it.
            let ancestor = joined
                .ancestors()
                .find(|a| std::fs::symlink_metadata(a).is_ok())
                .unwrap_or(folder);
            let inside = ancestor.canonicalize().is_ok_and(|c| c.starts_with(folder));
            if !inside {
                return Err(ManifestError::Bad(format!(
                    "writes: {entry} leads outside the folder"
                )));
            }
            writes.push(joined);
        }
    }
    Ok(AppKind::Serve {
        command: serve.command,
        writes,
    })
}
