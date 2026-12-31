use crate::{collection, model};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};

const FILE: &str = "startup.yaml";

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Mode {
    #[default]
    Continue,
    Home,
    NewRequest,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Startup {
    pub mode: Mode,
    pub last_home: bool,
    pub sidebar_width: Option<u16>,
}

fn directory() -> Result<PathBuf, String> {
    let profile = model::workspace_path()?;
    Ok(profile
        .parent()
        .ok_or("Could not locate the startup settings directory")?
        .to_path_buf())
}

impl Startup {
    pub fn load() -> Result<Self, String> {
        let directory = directory()?;
        if !directory.try_exists().map_err(|error| error.to_string())? {
            return Ok(Self::default());
        }
        let directory = collection::check_root(&directory)?;
        let Some(bytes) = collection::document(&directory, FILE)? else {
            return Ok(Self::default());
        };
        let mut startup: Self =
            serde_yaml_ng::from_slice(&bytes).map_err(|error| error.to_string())?;
        startup.sidebar_width = startup
            .sidebar_width
            .filter(|width| (220..=280).contains(width));
        Ok(startup)
    }

    pub fn save(&self) -> Result<(), String> {
        self.write(directory()?, false)
    }

    pub fn save_selection(&self) -> Result<(), String> {
        self.write(directory()?, true)
    }

    fn write(&self, directory: PathBuf, recover: bool) -> Result<(), String> {
        fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        let directory = collection::check_root(&directory)?;
        let previous = collection::document(&directory, FILE)?;
        if let Some(bytes) = previous.as_deref()
            && serde_yaml_ng::from_slice::<Self>(bytes).is_err()
        {
            if !recover {
                return Err("Startup settings are unreadable. Choose a startup mode in Settings to recover.".into());
            }
            let backup = directory.join(format!("{FILE}.invalid-{}", uuid::Uuid::new_v4()));
            collection::atomic_write(&backup, bytes, false)?;
            if collection::document(&directory, FILE)? != previous {
                return Err("Startup settings changed while recovering".into());
            }
        }
        let yaml = serde_yaml_ng::to_string(self).map_err(|error| error.to_string())?;
        collection::atomic_write(&directory.join(FILE), yaml.as_bytes(), previous.is_some())
    }
}

#[test]
fn startup_recovery_preserves_invalid_bytes_until_explicit_selection() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let file = dir.join(FILE);
    let broken = b"mode: [";
    fs::write(&file, broken).unwrap();
    let settings = Startup {
        mode: Mode::Home,
        ..Default::default()
    };
    assert!(settings.write(dir.into(), false).is_err());
    assert_eq!(fs::read(&file).unwrap(), broken);
    settings.write(dir.into(), true).unwrap();
    let backup = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path != &file)
        .unwrap();
    assert_eq!(fs::read(backup).unwrap(), broken);
    assert_eq!(
        serde_yaml_ng::from_slice::<Startup>(&fs::read(file).unwrap())
            .unwrap()
            .mode,
        Mode::Home
    );
}
