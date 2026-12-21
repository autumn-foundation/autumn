//! Cargo feature resolution for cfg-gated code.

use crate::routes::CargoFeatures;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// A crate of the scan.
pub(super) struct Package {
    pub(super) manifest: PathBuf,
    /// The canonical directory of the manifest.
    dir: PathBuf,
    /// The manifest text. Under resolver 2, it keeps only the target tables
    /// that are true on the host.
    text: String,
    /// The parsed form of `text`.
    table: toml::Table,
    /// The features that the crate declares, on any host.
    pub(super) declared: BTreeSet<String>,
    /// The root of the build of the crate: its workspace root, or its own
    /// directory when no workspace has it as a member. Each build is solved
    /// alone.
    root: PathBuf,
    /// `[workspace.dependencies]` of the root.
    workspace_deps: toml::Table,
    /// Each `[patch]` entry of the root with a path: the package name and the
    /// canonical directory.
    patches: HashMap<String, PathBuf>,
    /// Resolver 1 joins the features of dev, build and all target
    /// dependencies into the build.
    resolver_v1: bool,
}

/// What a crate asks for in one path dependency.
pub(super) struct DepRequest {
    /// The canonical directory of the dependency.
    dir: PathBuf,
    features: Vec<String>,
    /// Whether it asks for the default features.
    default: bool,
}

impl Package {
    /// Read the manifest at `manifest`. `None` when it has no `[package]`.
    pub(super) fn read(manifest: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(manifest).ok()?;
        let mut table = toml::from_str::<toml::Table>(&text).ok()?;
        table.get("package")?;
        let dir = std::fs::canonicalize(manifest.parent()?).ok()?;
        let declared = declared_features(&table);
        let (root, root_table) = if table.contains_key("workspace") {
            (dir.clone(), table.clone())
        } else {
            crate::edge_scan::find_governing_workspace(&dir)
                .unwrap_or_else(|| (dir.clone(), table.clone()))
        };
        let resolver_v1 = crate::edge_scan::resolver_v1_is_in_effect(&root, Some(&root_table));
        let workspace_deps = root_table
            .get("workspace")
            .and_then(|workspace| workspace.get("dependencies"))
            .and_then(toml::Value::as_table)
            .cloned()
            .unwrap_or_default();
        let patches = root_table
            .get("patch")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|sources| sources.values())
            .filter_map(toml::Value::as_table)
            .flat_map(|entries| entries.iter())
            .filter_map(|(key, entry)| {
                let path = entry.get("path")?.as_str()?;
                let name = entry
                    .get("package")
                    .and_then(toml::Value::as_str)
                    .unwrap_or(key);
                Some((
                    name.to_owned(),
                    std::fs::canonicalize(root.join(path)).ok()?,
                ))
            })
            .collect();
        // Under resolver 2, Cargo builds only the target tables of the host.
        let host_only = !resolver_v1
            && table
                .get_mut("target")
                .and_then(toml::Value::as_table_mut)
                .is_some_and(|targets| {
                    let before = targets.len();
                    targets.retain(|key, _| host_cfg(key) == Some(true));
                    targets.len() != before
                });
        let text = if host_only {
            toml::to_string(&table).ok()?
        } else {
            text
        };
        Some(Self {
            manifest: manifest.to_path_buf(),
            dir,
            text,
            table,
            declared,
            root,
            workspace_deps,
            patches,
            resolver_v1,
        })
    }

    /// The dependencies of the crate that are in its build: the normal ones
    /// of each host target. Resolver 1 adds the dev and build dependencies.
    fn dependencies(&self) -> impl Iterator<Item = (&String, &toml::Value)> {
        let kinds: &[&str] = if self.resolver_v1 {
            &["dependencies", "dev-dependencies", "build-dependencies"]
        } else {
            &["dependencies"]
        };
        let targets = self
            .table
            .get("target")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|targets| targets.values());
        std::iter::once(&self.table)
            .chain(targets.filter_map(toml::Value::as_table))
            .flat_map(move |table| kinds.iter().filter_map(|kind| table.get(*kind)))
            .filter_map(toml::Value::as_table)
            .flat_map(|deps| deps.iter())
    }

    /// The crate of the scan that the dependency `key` names: a `path`, a
    /// `workspace = true` entry with a path, or a `[patch]` entry with a path.
    /// `None` for a registry or a git dependency.
    fn path_dependency(&self, key: &str, spec: &toml::Value) -> Option<DepRequest> {
        let default_of = |table: &toml::Table| {
            table
                .get("default-features")
                .or_else(|| table.get("default_features"))
                .and_then(toml::Value::as_bool)
        };
        let empty = toml::Table::new();
        let spec = spec.as_table().unwrap_or(&empty);
        let own_default = default_of(spec);
        let mut features = string_list(spec.get("features"));
        let workspace = spec.get("workspace").and_then(toml::Value::as_bool) == Some(true);
        let (entry, base, default) = if workspace {
            let entry = self.workspace_deps.get(key)?.as_table()?;
            features.extend(string_list(entry.get("features")));
            // A member cannot turn off defaults that the workspace turns on.
            let default = default_of(entry).unwrap_or(true) || own_default.unwrap_or(false);
            (entry, &self.root, default)
        } else {
            (spec, &self.dir, own_default.unwrap_or(true))
        };
        let dir = if let Some(path) = entry.get("path").and_then(toml::Value::as_str) {
            std::fs::canonicalize(base.join(path)).ok()?
        } else {
            let name = entry
                .get("package")
                .and_then(toml::Value::as_str)
                .unwrap_or(key);
            self.patches.get(name)?.clone()
        };
        Some(DepRequest {
            dir,
            features,
            default,
        })
    }

    /// The features that the crate asks for in each path dependency that is
    /// on, for its `enabled` features and its `requested` names.
    fn dependency_requests(
        &self,
        enabled: &BTreeSet<String>,
        requested: &[String],
    ) -> Vec<DepRequest> {
        let features = self.table.get("features").and_then(toml::Value::as_table);
        // The entries of each enabled feature, and the requested names.
        let entries: Vec<String> = enabled
            .iter()
            .filter_map(|name| features.and_then(|features| features.get(name)))
            .flat_map(|list| string_list(Some(list)))
            .chain(requested.iter().cloned())
            .collect();
        let mut out = Vec::new();
        for (key, spec) in self.dependencies() {
            let Some(mut request) = self.path_dependency(key, spec) else {
                continue;
            };
            let optional = spec.get("optional").and_then(toml::Value::as_bool) == Some(true);
            let dep_entry = format!("dep:{key}");
            // An optional dependency is on when a `dep:` or a strong `key/…`
            // entry names it, or when its implicit feature is on.
            let on = !optional
                || entries.iter().any(|entry| {
                    *entry == dep_entry || entry.split_once('/').is_some_and(|(pkg, _)| pkg == key)
                })
                || (enabled.contains(key)
                    && !features.is_some_and(|features| features.contains_key(key)));
            if !on {
                continue;
            }
            request.features.extend(entries.iter().filter_map(|entry| {
                let (pkg, feature) = entry.split_once('/')?;
                (pkg.trim_end_matches('?') == key).then(|| feature.to_owned())
            }));
            out.push(request);
        }
        out
    }
}

/// The strings of a TOML array. Empty for any other value.
pub(super) fn string_list(value: Option<&toml::Value>) -> Vec<String> {
    value
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// The enabled features of each package, in order.
///
/// Each crate starts from its own `--features` names. Then each crate turns
/// on what it asks for in its path dependencies, until nothing changes. The
/// sets only grow, and the names are finite, so the loop ends.
pub(super) fn solve_features(
    packages: &[Package],
    selection: &CargoFeatures,
) -> Vec<BTreeSet<String>> {
    let by_dir: HashMap<&Path, usize> = packages
        .iter()
        .enumerate()
        .map(|(index, package)| (package.dir.as_path(), index))
        .collect();
    let own: Vec<Vec<String>> = packages
        .iter()
        .map(|package| own_requests(&package.declared, selection))
        .collect();
    let mut extra: Vec<BTreeSet<String>> = vec![BTreeSet::new(); packages.len()];
    loop {
        let enabled: Vec<BTreeSet<String>> = packages
            .iter()
            .zip(own.iter().zip(&extra))
            .map(|(package, (own, extra))| {
                enabled_from(&package.text, own, extra, selection.no_default)
            })
            .collect();
        let mut changed = false;
        for (index, package) in packages.iter().enumerate() {
            let requested: Vec<String> = own[index].iter().chain(&extra[index]).cloned().collect();
            for request in package.dependency_requests(&enabled[index], &requested) {
                // Cargo builds each workspace alone.
                let Some(&target) = by_dir
                    .get(request.dir.as_path())
                    .filter(|&&target| packages[target].root == package.root)
                else {
                    continue;
                };
                let names = request
                    .features
                    .into_iter()
                    .chain(request.default.then(|| "default".to_owned()));
                for name in names {
                    // As Cargo does, a name the crate does not declare is
                    // not a feature of it.
                    if packages[target].declared.contains(&name) {
                        changed |= extra[target].insert(name);
                    }
                }
            }
        }
        if !changed {
            return enabled;
        }
    }
}

/// Whether a `[target.'…']` key holds on the host that runs the scan: a
/// `cfg(…)` predicate, or a target triple. `None` when the scan cannot decide
/// it.
pub(super) fn host_cfg(key: &str) -> Option<bool> {
    if !key.trim_start().starts_with("cfg") {
        let host = env!("AUTUMN_HOST_TARGET");
        return (!host.is_empty()).then(|| key.trim() == host);
    }
    let meta = syn::parse_str::<syn::Meta>(key).ok()?;
    let syn::Meta::List(list) = &meta else {
        return None;
    };
    if !list.path.is_ident("cfg") {
        return None;
    }
    host_cfg_meta(&list.parse_args().ok()?)
}

/// [`host_cfg`] for one predicate.
pub(super) fn host_cfg_meta(meta: &syn::Meta) -> Option<bool> {
    use syn::punctuated::Punctuated;
    match meta {
        syn::Meta::Path(path) => {
            if path.is_ident("unix") {
                Some(cfg!(unix))
            } else if path.is_ident("windows") {
                Some(cfg!(windows))
            } else {
                None
            }
        }
        syn::Meta::NameValue(pair) => {
            let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(value),
                ..
            }) = &pair.value
            else {
                return None;
            };
            let host = match pair.path.get_ident()?.to_string().as_str() {
                "target_os" => std::env::consts::OS.to_owned(),
                "target_family" => std::env::consts::FAMILY.to_owned(),
                "target_arch" => std::env::consts::ARCH.to_owned(),
                "target_pointer_width" => usize::BITS.to_string(),
                "target_env" => env!("AUTUMN_TARGET_ENV").to_owned(),
                "target_vendor" => env!("AUTUMN_TARGET_VENDOR").to_owned(),
                "target_endian" => if cfg!(target_endian = "little") {
                    "little"
                } else {
                    "big"
                }
                .to_owned(),
                _ => return None,
            };
            Some(value.value() == host)
        }
        syn::Meta::List(list) => {
            let args = list
                .parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
                .ok()?;
            let values: Vec<Option<bool>> = args.iter().map(host_cfg_meta).collect();
            // One value that decides the list, or else all values known.
            let fold = |decides: bool| {
                if values.contains(&Some(decides)) {
                    Some(decides)
                } else if values.iter().all(Option::is_some) {
                    Some(!decides)
                } else {
                    None
                }
            };
            if list.path.is_ident("not") && args.len() == 1 {
                values[0].map(|on| !on)
            } else if list.path.is_ident("all") {
                fold(false)
            } else if list.path.is_ident("any") {
                fold(true)
            } else {
                None
            }
        }
    }
}

/// The feature names in `selection`, split as Cargo splits them.
pub(super) fn requested_names(selection: &CargoFeatures) -> Vec<String> {
    selection
        .features
        .iter()
        .flat_map(|entry| entry.split([',', ' ']))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The features that a package declares: its `[features]` keys and its
/// optional dependencies.
pub(super) fn declared_features(table: &toml::Table) -> BTreeSet<String> {
    let features = table.get("features").and_then(toml::Value::as_table);
    let mut declared: BTreeSet<String> = features
        .into_iter()
        .flat_map(|features| features.keys().cloned())
        .collect();
    // An optional normal or build dependency is also a feature of the same
    // name, unless a `dep:name` entry suppresses that implicit feature.
    let targets = table
        .get("target")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(|targets| targets.values());
    declared.extend(
        std::iter::once(table)
            .chain(targets.filter_map(toml::Value::as_table))
            .flat_map(|table| [table.get("dependencies"), table.get("build-dependencies")])
            .filter_map(|deps| deps.and_then(toml::Value::as_table))
            .flat_map(|deps| deps.iter())
            .filter(|(_, dep)| dep.get("optional").and_then(toml::Value::as_bool) == Some(true))
            .filter(|(name, _)| !crate::edge_scan::implicit_feature_is_suppressed(features, name))
            .map(|(name, _)| name.clone()),
    );
    declared
}

/// The names that `selection` asks for in a package with the `declared`
/// features. As Cargo does, a plain name counts only in a package that
/// declares it. A
/// `pkg/feature` name is kept for [`enabled_from`] to resolve.
pub(super) fn own_requests(declared: &BTreeSet<String>, selection: &CargoFeatures) -> Vec<String> {
    let mut names: Vec<String> = requested_names(selection)
        .into_iter()
        .filter(|name| name.contains('/') || declared.contains(name))
        .collect();
    if selection.all {
        names.extend(declared.iter().cloned());
    }
    names
}

/// The features that `selection`, plus the `extra` names that dependents
/// ask for, turn on for the package in `manifest`. `None` for a manifest with
/// no `[package]` (a virtual workspace).
#[cfg(test)]
pub(super) fn enabled_features(
    manifest: &str,
    selection: &CargoFeatures,
    extra: &BTreeSet<String>,
) -> Option<BTreeSet<String>> {
    let table = toml::from_str::<toml::Table>(manifest).ok()?;
    table.get("package")?;
    let own = own_requests(&declared_features(&table), selection);
    Some(enabled_from(manifest, &own, extra, selection.no_default))
}

/// The features that the `own` and `extra` names turn on for the package in
/// `manifest`.
pub(super) fn enabled_from(
    manifest: &str,
    own: &[String],
    extra: &BTreeSet<String>,
    no_default: bool,
) -> BTreeSet<String> {
    let requested: Vec<&str> = own.iter().chain(extra).map(String::as_str).collect();
    // `true`: an optional dependency of any target table counts. With `false`,
    // the edge scan keeps only the edge capsule's targets.
    crate::edge_scan::enabled_features_with_defaults(
        manifest,
        &requested,
        true,
        if no_default {
            crate::edge_scan::DefaultFeatures::Off
        } else {
            crate::edge_scan::DefaultFeatures::On
        },
    )
}
