//! Core logic for extensions.yaml file.

/*
 * Copyright (C) 2020 Red Hat, Inc.
 *
 * SPDX-License-Identifier: Apache-2.0 OR MIT
 */

use anyhow::{bail, Context, Result};
use cap_std::fs::Dir;
use cap_std::fs::{Permissions, PermissionsExt};
use cap_std_ext::cap_std;
use cap_std_ext::dirext::CapStdExtDirExt;
use serde_derive::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read;

use crate::cxxrsutil::*;
use crate::ffi::StringMapping;
use crate::utils;
use crate::Treefile;
use crate::{BaseComposeConfigFields, TreeComposeConfig};

const RPMOSTREE_EXTENSIONS_STATE_FILE: &str = ".rpm-ostree-state-chksum";

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "kebab-case")]
pub struct Extensions {
    #[serde(deserialize_with = "utils::deserialize_null_default")]
    extensions: HashMap<String, Extension>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repos: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "kebab-case")]
pub struct Extension {
    #[serde(deserialize_with = "utils::deserialize_null_default")]
    packages: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repos: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    architectures: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    match_base_evr: Option<String>,
    #[serde(default)]
    kind: ExtensionKind,
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[derive(Default)]
enum ExtensionKind {
    #[default]
    OsExtension,
    Development,
}

fn extensions_load_stream(
    stream: &mut impl std::io::Read,
    basearch: &str,
    base_pkgs: &[StringMapping],
) -> Result<Box<Extensions>> {
    let mut parsed: Extensions = utils::yaml_from_reader(stream)?;

    parsed.extensions.retain(|_, ext| {
        ext.architectures
            .as_ref()
            .map(|v| v.iter().any(|a| a == basearch))
            .unwrap_or(true)
    });

    let base_pkgs: HashMap<&str, &str> = base_pkgs
        .iter()
        .map(|i| (i.k.as_str(), i.v.as_str()))
        .collect();

    for (_, ext) in parsed.extensions.iter_mut() {
        // Extend the global extension state with the per-extension repos and modules,
        // after we've done architecture filtering.
        if let Some(repos) = parsed.repos.as_mut() {
            repos.extend(ext.repos.take().unwrap_or_default());
        } else {
            parsed.repos = ext.repos.take();
        }
        if ext.kind == ExtensionKind::OsExtension {
            for pkg in &ext.packages {
                if base_pkgs.contains_key(pkg.as_str()) {
                    bail!("package {} already present in base", pkg);
                }
            }
        }
        if let Some(ref matched_base_pkg) = ext.match_base_evr {
            let evr = base_pkgs
                .get(matched_base_pkg.as_str())
                .with_context(|| format!("couldn't find base package {}", matched_base_pkg))?;
            let pkgs = ext
                .packages
                .iter()
                .map(|pkg| format!("{}-{}", pkg, evr))
                .collect();
            ext.packages = pkgs;
        }
    }

    Ok(Box::new(parsed))
}

pub(crate) fn extensions_load(
    path: &str,
    basearch: &str,
    base_pkgs: &Vec<StringMapping>,
) -> CxxResult<Box<Extensions>> {
    let f = utils::open_file(path)?;
    let mut f = std::io::BufReader::new(f);
    Ok(extensions_load_stream(&mut f, basearch, base_pkgs)
        .with_context(|| format!("parsing {}", path))?)
}

impl Extensions {
    pub(crate) fn get_repos(&self) -> Vec<String> {
        self.repos.as_ref().cloned().unwrap_or_default()
    }

    pub(crate) fn get_os_extension_packages(&self) -> Vec<String> {
        self.extensions
            .iter()
            .filter(|(_, ext)| ext.kind == ExtensionKind::OsExtension)
            .flat_map(|(_, ext)| ext.packages.iter().cloned())
            .collect()
    }

    pub(crate) fn get_development_packages(&self) -> Vec<String> {
        self.extensions
            .iter()
            .filter(|(_, ext)| ext.kind == ExtensionKind::Development)
            .flat_map(|(_, ext)| ext.packages.iter().cloned())
            .collect()
    }

    pub(crate) fn state_checksum_changed(&self, chksum: &str, output_dir: &str) -> CxxResult<bool> {
        let output_dir = Dir::open_ambient_dir(output_dir, cap_std::ambient_authority())?;
        let f = output_dir.open_optional(RPMOSTREE_EXTENSIONS_STATE_FILE)?;
        let prev_checksum = f
            .map(|mut f| -> Result<_> {
                let mut s = String::new();
                f.read_to_string(&mut s)?;
                Ok(s)
            })
            .transpose()?;
        if let Some(prev_chksum) = prev_checksum {
            Ok(prev_chksum != chksum)
        } else {
            Ok(true)
        }
    }

    pub(crate) fn update_state_checksum(&self, chksum: &str, output_dir: &str) -> CxxResult<()> {
        let output_dir = Dir::open_ambient_dir(output_dir, cap_std::ambient_authority())?;
        Ok(output_dir
            .atomic_write_with_perms(
                RPMOSTREE_EXTENSIONS_STATE_FILE,
                chksum,
                Permissions::from_mode(0o644),
            )
            .with_context(|| format!("updating state file {}", RPMOSTREE_EXTENSIONS_STATE_FILE))?)
    }

    pub(crate) fn serialize_to_dir(&self, output_dir: &str) -> CxxResult<()> {
        let output_dir = Dir::open_ambient_dir(output_dir, cap_std::ambient_authority())?;
        Ok(output_dir
            .atomic_replace_with("extensions.json", |w| -> Result<_> {
                Ok(serde_json::to_writer_pretty(w, self)?)
            })
            .context("while serializing")?)
    }

    /// Create a treefile representing just what needs to be installed for extensions. This
    /// includes all information related to packages, modules, and repos.
    pub(crate) fn generate_treefile(&self, src: &Treefile) -> CxxResult<Box<Treefile>> {
        let mut repos = src.parsed.base.repos.clone().unwrap_or_default();
        repos.extend(self.repos.iter().flatten().cloned());
        let parsed = TreeComposeConfig {
            base: BaseComposeConfigFields {
                repos: Some(repos),
                repovars: src.parsed.base.repovars.clone(),
                releasever: src.parsed.base.releasever.clone(),
                ..Default::default()
            },
            packages: Some(self.get_os_extension_packages().into_iter().collect()),
            ..Default::default()
        };
        Ok(Box::new(Treefile {
            directory: src.directory.clone(),
            parsed,
            externals: Default::default(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn base_rpmdb() -> Vec<StringMapping> {
        vec![
            StringMapping {
                k: "systemd".into(),
                v: "246.9-3".into(),
            },
            StringMapping {
                k: "foobar".into(),
                v: "1.2-3".into(),
            },
        ]
    }

    #[test]
    fn empty_collections() {
        // As with serde_yaml, an empty value is an empty list or map; `~` is
        // accepted too
        for buf in [
            "extensions:\n",
            "extensions: ~\n",
            "extensions: {}\n",
            "extensions:\n  foo:\n    packages:\n",
            "extensions:\n  foo:\n    packages: ~\n",
            "extensions:\n  foo:\n    packages: []\n",
        ] {
            let mut input = Cursor::new(buf);
            let extensions = extensions_load_stream(&mut input, "x86_64", &base_rpmdb()).unwrap();
            assert!(extensions.get_os_extension_packages().is_empty(), "{buf}");
        }
        // A missing field is still an error
        for (buf, field) in [
            ("repos: [a]\n", "extensions"),
            ("extensions:\n  foo:\n    kind: development\n", "packages"),
        ] {
            let mut input = Cursor::new(buf);
            let e = extensions_load_stream(&mut input, "x86_64", &base_rpmdb()).unwrap_err();
            assert!(
                e.to_string().contains(&format!("missing field `{field}`")),
                "{buf}: {e}"
            );
        }
    }

    #[test]
    fn basic() {
        let buf = r###"
repos:
    - my-repo
extensions:
    bazboo:
        packages:
            - bazboo
"###;
        let mut input = Cursor::new(buf);
        let extensions = extensions_load_stream(&mut input, "x86_64", &base_rpmdb()).unwrap();
        assert!(extensions.get_repos() == vec!["my-repo"]);
        assert!(extensions.get_os_extension_packages() == vec!["bazboo"]);
        assert!(extensions.get_development_packages().is_empty());

        let src_tf = crate::Treefile::new_from_string(
            crate::utils::InputFormat::JSON,
            crate::treefile::tests::VALID_PRELUDE_JS,
        )
        .unwrap();
        let tf = extensions.generate_treefile(&src_tf).unwrap();

        assert_ne!(src_tf.parsed, tf.parsed);

        let allrepos: Vec<_> = tf
            .parsed
            .base
            .repos
            .as_ref()
            .unwrap()
            .iter()
            .map(|s| s.as_str())
            .collect();
        // rpm-md repos are unioned
        assert_eq!(allrepos, vec!["baserepo", "my-repo"]);
        // packages are reset to just extension packages
        assert_eq!(tf.parsed.packages.as_ref().unwrap().len(), 1);
        assert_eq!(
            tf.parsed.packages.iter().flatten().next().unwrap(),
            "bazboo"
        );
        // Other bits shouldn't be there.
        assert!(src_tf.parsed.base.treeref.is_some());
        assert!(tf.parsed.base.treeref.is_none());
    }

    #[test]
    fn ext_in_base() {
        let buf = r###"
extensions:
    foobar:
        packages:
            - foobar
"###;
        let mut input = Cursor::new(buf);
        match extensions_load_stream(&mut input, "x86_64", &base_rpmdb()) {
            Ok(_) => panic!("expected failure from extension in base"),
            Err(ref e) => assert!(e.to_string() == "package foobar already present in base"),
        }
    }

    #[test]
    fn ext_in_devel() {
        let buf = r###"
extensions:
    foobar:
        packages:
            - foobar
        kind: development
"###;
        let mut input = std::io::BufReader::new(buf.as_bytes());
        let extensions = extensions_load_stream(&mut input, "x86_64", &base_rpmdb()).unwrap();
        assert!(extensions.get_os_extension_packages().is_empty());
        assert!(extensions.get_development_packages() == vec!["foobar"]);
    }

    #[test]
    fn basearch_filter() {
        let buf = r###"
repos:
    - baserepo
modules:
    enable:
        - virt:av
extensions:
    bazboo:
        packages:
            - bazboo
        repos:
            - bazboo-repo
        architectures:
            - x86_64
    dodo:
        packages:
            - dodo
            - dada
        architectures:
            - s390x
    foo:
        packages:
            - foo
        repos:
            - foo-repo
        architectures:
            - ppc64le
"###;
        let mut input = std::io::BufReader::new(buf.as_bytes());
        let extensions = extensions_load_stream(&mut input, "x86_64", &base_rpmdb()).unwrap();
        assert!(extensions.get_os_extension_packages() == vec!["bazboo"]);
        assert_eq!(extensions.get_repos().len(), 2);
        assert_eq!(extensions.get_repos()[1], "bazboo-repo");

        let mut input = std::io::BufReader::new(buf.as_bytes());
        let extensions = extensions_load_stream(&mut input, "s390x", &base_rpmdb()).unwrap();
        assert!(extensions.get_os_extension_packages() == vec!["dodo", "dada"]);
        assert_eq!(extensions.get_repos().len(), 1);
        assert_eq!(extensions.get_repos()[0], "baserepo");

        let mut input = std::io::BufReader::new(buf.as_bytes());
        let extensions = extensions_load_stream(&mut input, "ppc64le", &base_rpmdb()).unwrap();
        assert_eq!(extensions.get_os_extension_packages(), vec!["foo"]);
        assert_eq!(extensions.get_repos().len(), 2);
        assert_eq!(extensions.get_repos()[1], "foo-repo");
    }

    #[test]
    fn matching_evr() {
        let buf = r###"
extensions:
    foobar-ext:
        packages:
            - foobar-ext
        match-base-evr: foobar
        kind: os-extension
    devel:
        packages:
            - foobar-devel
        match-base-evr: foobar
        kind: development
"###;
        let mut input = std::io::BufReader::new(buf.as_bytes());
        let extensions = extensions_load_stream(&mut input, "x86_64", &base_rpmdb()).unwrap();
        assert!(extensions.get_os_extension_packages() == vec!["foobar-ext-1.2-3"]);
        assert!(extensions.get_development_packages() == vec!["foobar-devel-1.2-3"]);
    }
}
