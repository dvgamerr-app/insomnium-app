use crate::collection::{atomic_write, check_root, document, safe_component};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

pub const FILE: &str = "workspace.yaml";
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    collections: Vec<String>,
}

pub fn parse(bytes: &[u8]) -> Result<Vec<String>, String> {
    Ok(decode(bytes)?.collections)
}

fn decode(bytes: &[u8]) -> Result<Manifest, String> {
    if bytes.len() > 512 * 1024 {
        return Err("Workspace manifest exceeds 512 KiB".into());
    }
    let manifest: Manifest =
        serde_yaml_ng::from_slice(bytes).map_err(|e| format!("Invalid workspace.yaml: {e}"))?;
    if let Some(name) = &manifest.name {
        check_name(name)?;
    }
    let mut seen = HashSet::new();
    if !(1..=512).contains(&manifest.collections.len())
        || manifest.collections.iter().any(|n| {
            !safe_component(n)
                || n.starts_with('.')
                || n.trim() != n
                || n.encode_utf16().count() > 255
                || !seen.insert(n.to_lowercase())
        })
    {
        return Err("Expected 1–512 distinct direct collection folders in workspace.yaml".into());
    }
    Ok(manifest)
}

fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 256
        || name.trim() != name
        || name.chars().any(char::is_control)
    {
        return Err("Enter a workspace name of 1–256 bytes".into());
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Binding {
    pub root: PathBuf,
    pub folders: Vec<String>,
    pub name: Option<String>,
}

impl Binding {
    pub fn open(path: &Path) -> Result<Self, String> {
        let root = check_root(path)?;
        let manifest = decode(
            &document(&root, FILE)?.ok_or("Choose the workspace root containing workspace.yaml")?,
        )?;
        Ok(Self {
            root,
            folders: manifest.collections,
            name: manifest.name,
        })
    }
    pub fn new(path: &Path) -> Result<Self, String> {
        let root = check_root(path)?;
        if fs::read_dir(&root)
            .map_err(|e| e.to_string())?
            .next()
            .is_some()
        {
            return Err(
                "Select an empty folder for the workspace copy, or open an existing workspace"
                    .into(),
            );
        }
        Ok(Self {
            root,
            folders: Vec::new(),
            name: None,
        })
    }
    pub fn create(path: &Path, name: &str) -> Result<Self, String> {
        check_name(name)?;
        if !path.try_exists().map_err(|e| e.to_string())? {
            let parent = check_root(path.parent().ok_or("Choose a local folder")?)?;
            let child = path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| safe_component(name))
                .ok_or("Choose a valid folder name")?;
            fs::create_dir(parent.join(child))
                .map_err(|e| format!("Cannot create workspace folder: {e}"))?;
        }
        let mut binding = Self::new(path)?;
        binding.name = Some(name.to_owned());
        let first = binding.child("Default")?;
        fs::create_dir(&first).map_err(|e| format!("Cannot create the default collection: {e}"))?;
        crate::collection::Collection::create(&first, "Default")?;
        binding.publish(vec![first])?;
        Ok(binding)
    }
    pub fn roots(&self) -> Vec<PathBuf> {
        self.folders
            .iter()
            .map(|name| self.root.join(name))
            .collect()
    }
    pub fn check(&self) -> Result<(), String> {
        if self.folders.is_empty() {
            if document(&self.root, FILE)?.is_none() {
                return Ok(());
            }
        } else {
            let current = Self::open(&self.root)?;
            if current.folders == self.folders && current.name == self.name {
                return Ok(());
            }
        }
        Err("Workspace membership changed on disk. Reopen the workspace before saving.".into())
    }
    pub fn child(&self, name: &str) -> Result<PathBuf, String> {
        if !safe_component(name)
            || name.starts_with('.')
            || name.trim() != name
            || name.encode_utf16().count() > 255
        {
            return Err("Choose a valid workspace folder name".into());
        }
        Ok(self.root.join(name))
    }
    pub fn publish(&mut self, roots: Vec<PathBuf>) -> Result<(), String> {
        let mut names = roots
            .iter()
            .map(|path| {
                if path.parent() != Some(self.root.as_path()) {
                    return Err("All collections must be direct folders of this workspace");
                }
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_owned)
                    .ok_or("Invalid collection folder")
            })
            .collect::<Result<Vec<_>, _>>()?;
        let positions: std::collections::HashMap<_, _> = self
            .folders
            .iter()
            .enumerate()
            .map(|(i, n)| (n, i))
            .collect();
        names.sort_by_key(|n| positions.get(n).copied().unwrap_or(usize::MAX));
        if names == self.folders {
            return Ok(());
        }
        self.write_manifest(self.name.clone(), names)
    }

    pub fn rename(&mut self, name: &str) -> Result<(), String> {
        check_name(name)?;
        self.write_manifest(Some(name.to_owned()), self.folders.clone())
    }

    fn write_manifest(&mut self, name: Option<String>, names: Vec<String>) -> Result<(), String> {
        let yaml = serde_yaml_ng::to_string(&Manifest {
            name: name.clone(),
            collections: names,
        })
        .map_err(|e| e.to_string())?;
        let folders = parse(yaml.as_bytes())?;
        self.check()?;
        atomic_write(
            &self.root.join(FILE),
            yaml.as_bytes(),
            !self.folders.is_empty(),
        )?;
        self.name = name;
        self.folders = folders;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_manifest_scopes_sibling_collections_and_rejects_path_escape() {
        let dir = tempfile::tempdir().unwrap();
        let mut binding = Binding::new(dir.path()).unwrap();
        let roots = vec![
            binding.child("Alpha").unwrap(),
            binding.child("Beta").unwrap(),
        ];
        binding.publish(roots.clone()).unwrap();
        assert_eq!(Binding::open(dir.path()).unwrap().roots(), roots);
        for yaml in [
            "collections: []",
            "collections: [../secret]",
            "collections: [A, a]",
            "collections: [A/B]",
            "collections: [.git]",
            "collections: ['C:\\private']",
        ] {
            assert!(parse(yaml.as_bytes()).is_err(), "{yaml}");
        }
        fs::write(dir.path().join(FILE), "collections: [Other]").unwrap();
        assert!(binding.publish(vec![roots[0].clone()]).is_err());
    }
}
