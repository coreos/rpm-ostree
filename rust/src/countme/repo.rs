// SPDX-License-Identifier: Apache-2.0 OR MIT

use anyhow::{Context, Result};
use fn_error_context::context;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use ini::Ini;

use crate::ffi::RepoDefinition;
use crate::utils;
use crate::{get_repos_dirs, shadowed_repo_definitions};

/// Repository configuration
/// Not exhaustive and only includes the options needed for Count Me support.
#[derive(Debug)]
pub struct Repo {
    id: String,
    /// The .repo file defining it
    path: PathBuf,
    // Not needed right now
    // name: String,
    enabled: bool,
    count_me: bool,
    meta_link: String,
}

/// From https://github.com/rpm-software-management/libdnf/blob/45981d5f53980dac362900df65bcb2652aa8d7c7/libdnf/conf/OptionBool.hpp#L30-L31
fn is_true(string: &str) -> bool {
    string == "1" || string == "yes" || string == "true" || string == "on"
}

/// Read the .repo files from a single directory in name order, appending to
/// `repos`. Silently skips the directory if it does not exist.
fn collect_repos_from_dir(dir: &Path, repos: &mut Vec<Repo>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(e).with_context(|| format!("Could not list files in: {}", dir.display()))
        }
    };
    let mut paths = entries
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("Could not list files in: {}", dir.display()))?;
    paths.retain(|p| p.extension().is_some_and(|ext| ext == "repo"));
    paths.sort();
    for path in paths {
        match parse_repo_file(&path) {
            Err(e) => {
                eprintln!(
                    "Failed to parse repo config file '{}': {}",
                    path.display(),
                    e
                )
            }
            Ok(mut r) => repos.append(&mut r),
        }
    }
    Ok(())
}

/// Read all repository configuration from the repo config directories. Like
/// dnf5 and rpm-ostree, only the first definition of each repo id is used.
pub fn all() -> Result<Vec<Repo>> {
    all_in(&get_repos_dirs())
}

fn all_in(dirs: &Vec<String>) -> Result<Vec<Repo>> {
    let mut repos = Vec::new();
    for dir in dirs {
        collect_repos_from_dir(Path::new(dir), &mut repos)?;
    }
    let defs = repos
        .iter()
        .map(|r| RepoDefinition {
            id: r.id.clone(),
            filename: r.path.to_string_lossy().into_owned(),
        })
        .collect();
    let shadowed: HashSet<_> = shadowed_repo_definitions(dirs, &defs)
        .into_iter()
        .map(|s| s.index)
        .collect();
    Ok(repos
        .into_iter()
        .enumerate()
        .filter_map(|(i, r)| (!shadowed.contains(&i)).then_some(r))
        .collect())
}

/// Read repository configuration from a file
#[context("Parsing repo file {:?}", path)]
fn parse_repo_file(path: &PathBuf) -> Result<Vec<Repo>> {
    let i = Ini::load_from_file(path)?;
    let mut repos = Vec::new();
    for (sec, prop) in i.iter() {
        let mut repo = match sec {
            None => {
                continue;
            }
            Some(s) => Repo {
                id: s.to_string(),
                path: path.clone(),
                // Like in libdnf and dnf5
                enabled: true,
                count_me: false,
                meta_link: "".to_string(),
            },
        };
        for (k, v) in prop.iter() {
            match k {
                "countme" => {
                    if is_true(v) {
                        repo.count_me = true
                    }
                }
                "enabled" => repo.enabled = is_true(v),
                "metalink" => repo.meta_link = String::from(v),
                _ => {}
            }
        }
        repos.push(repo);
    }
    Ok(repos)
}

impl Repo {
    /// Returns true if this repo is
    /// - enabled
    /// - configured for sending a Count Me request
    /// - has a non-empty metalink URL
    pub fn count_me(&self) -> bool {
        self.enabled && self.count_me && !self.meta_link.is_empty()
    }

    /// Get the metalink URL for the repo with variables replaced
    pub fn metalink(&self, version_id: &str) -> String {
        self.meta_link
            .clone()
            .replace("$releasever", version_id)
            .replace("$basearch", &utils::get_rpm_basearch())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_in_precedence() -> Result<()> {
        let td = tempfile::tempdir()?;
        let etc = td.path().join("etc");
        let usr = td.path().join("usr");
        let files = [
            (&usr, "fedora.repo", "[fedora]\nenabled=1\ncountme=1\nmetalink=https://usr/fedora\n[other]\nenabled=1\ncountme=1\nmetalink=https://usr/other\n"),
            (&usr, "updates.repo", "[updates]\nenabled=1\ncountme=1\nmetalink=https://usr/updates\n"),
            // Shadows the whole of usr/fedora.repo's [fedora] section
            (&etc, "fedora.repo", "[fedora]\nenabled=0\n"),
            // Same id from another file name, and later in sort order; enabled by default
            (&etc, "zz-updates.repo", "[updates]\ncountme=1\nmetalink=https://etc/updates\n"),
            (&etc, "b.repo", "[local]\nenabled=1\ncountme=1\nmetalink=https://etc/b\n"),
            (&etc, "a.repo", "[local]\nenabled=1\ncountme=1\nmetalink=https://etc/a\n"),
            // Not a .repo file, so ignored like libdnf and dnf5 do
            (&etc, "other.repo.rpmsave", "[other]\nenabled=0\n"),
        ];
        for (dir, name, content) in files {
            fs::create_dir_all(dir)?;
            fs::write(dir.join(name), content)?;
        }
        let dirs = [&etc, &usr, &td.path().join("missing")]
            .iter()
            .map(|d| d.to_str().unwrap().to_string())
            .collect();
        let mut repos: Vec<_> = all_in(&dirs)?
            .iter()
            .map(|r| (r.id.clone(), r.count_me(), r.meta_link.clone()))
            .collect();
        repos.sort();
        let expected = [
            ("fedora", false, ""),
            ("local", true, "https://etc/a"),
            ("other", true, "https://usr/other"),
            ("updates", true, "https://etc/updates"),
        ]
        .map(|(id, count_me, metalink)| (id.to_string(), count_me, metalink.to_string()));
        assert_eq!(repos, expected);
        Ok(())
    }
}
