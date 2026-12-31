use super::*;
use gpui_component::tooltip::Tooltip;
use std::{fs, io::ErrorKind, path::PathBuf, time::UNIX_EPOCH};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const PROFILE: &str = "local profile folder location path open folder copy path storage";
const BACKUP: &str = "profile backup last modified date time review restore repair recovery";

fn matches_row(query: &str, keywords: &str) -> bool {
    query == "data & storage"
        || query == "storage"
        || query == "data"
        || query.split_whitespace().all(|term| keywords.contains(term))
}

#[derive(Default)]
pub(super) struct StorageSettings {
    profile: Option<PathBuf>,
    profile_error: Option<String>,
    backup: Option<Result<String, String>>,
}

impl Client {
    pub(super) fn storage_settings_prepare(&mut self) {
        if self.storage_settings.profile.is_none() && self.storage_settings.profile_error.is_none()
        {
            self.storage_settings_refresh();
        }
    }

    fn storage_settings_refresh(&mut self) {
        let profile = match model::active_profile() {
            Ok(profile) => profile,
            Err(error) => {
                self.storage_settings = StorageSettings {
                    profile_error: Some(error),
                    ..Default::default()
                };
                return;
            }
        };
        let backup_path = profile.with_file_name("profile.backup.yaml");
        let backup = match fs::symlink_metadata(backup_path) {
            Ok(metadata) if metadata.is_file() => Some(
                metadata
                    .modified()
                    .map_err(|error| format!("Could not read the backup timestamp. {error}"))
                    .and_then(|modified| {
                        let seconds = match modified.duration_since(UNIX_EPOCH) {
                            Ok(duration) => i128::from(duration.as_secs()),
                            Err(error) => -i128::from(error.duration().as_secs()),
                        };
                        i64::try_from(seconds)
                            .ok()
                            .and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok())
                            .and_then(|timestamp| timestamp.format(&Rfc3339).ok())
                            .ok_or_else(|| {
                                "Backup timestamp is outside the supported date range.".into()
                            })
                    }),
            ),
            Ok(_) => Some(Err("The backup path must be a regular file.".into())),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => Some(Err(format!("Could not inspect the backup. {error}"))),
        };
        self.storage_settings = StorageSettings {
            profile: Some(profile),
            profile_error: None,
            backup,
        };
    }

    pub(super) fn storage_settings_matches(query: &str) -> bool {
        [PROFILE, BACKUP]
            .into_iter()
            .any(|keywords| matches_row(query, keywords))
    }

    pub(super) fn storage_settings_view(&self, query: &str, cx: &Context<Self>) -> Div {
        let storage = &self.storage_settings;
        let p = theme::Palette::new(&self.data.preferences);
        let label = |name| {
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(name)
        };
        let detail = || div().text_sm().text_color(p.secondary_text);
        let section = || {
            v_flex()
                .min_w_0()
                .gap_2()
                .pb_4()
                .border_b_1()
                .border_color(p.divider)
        };
        let actions = || h_flex().gap_2().flex_wrap();
        let button = |action, label| self.button(action, 0, label, false, cx);
        let profile_path = storage
            .profile
            .as_ref()
            .map(|path| path.display().to_string());

        v_flex()
            .gap_4()
            .when(matches_row(query, PROFILE), |body| {
                body.child(
                    section()
                        .child(label("Local profile"))
                        .when_some(profile_path, |row, path| {
                            row.child(
                                detail()
                                    .id("settings-profile-path")
                                    .w_full()
                                    .child(path.clone())
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(path.clone()).build(window, cx)
                                    }),
                            )
                        })
                        .when_some(storage.profile_error.clone(), |row, error| {
                            row.child(detail().child(error))
                        })
                        .child(
                            actions()
                                .when(storage.profile.is_some(), |row| {
                                    row.child(button("StorageUI:open", "Open folder"))
                                        .child(button("StorageUI:copy", "Copy path"))
                                })
                                ,
                        ),
                )
            })
            .when(matches_row(query, BACKUP), |body| {
                let status = match &storage.backup {
                    Some(Ok(modified)) => format!("Last modified · {modified}"),
                    Some(Err(error)) => error.clone(),
                    None if storage.profile.is_none() => "Backup status unavailable.".into(),
                    None => "No local backup found.".into(),
                };
                body.child(
                    section()
                        .child(label("Profile backup"))
                        .child(detail().child(status))
                        .when(storage.backup.as_ref().is_some_and(Result::is_ok), |row| {
                            row.child(detail().child(
                                "Restoring can replace unsaved edits, requests, and history in the open profile.",
                            ))
                            .child(actions().child(button("StorageUI:review", "Review backup")))
                        })
                        .when(self.recovering && self.data.reviewed_backup.is_some(), |row| {
                            row.child(detail().child(
                                "Repair installs the reviewed profile and preserves the original files.",
                            ))
                            .child(actions().child(button("Repair", "Repair profile")))
                        }),
                )
            })
    }

    pub(super) fn storage_settings_action(
        &mut self,
        action: &'static str,
        _index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match action {
            "StorageUI:open" | "StorageUI:copy" => {
                let path = self
                    .storage_settings
                    .profile
                    .as_ref()
                    .ok_or("Profile path unavailable")?;
                if action == "StorageUI:open" {
                    let folder = path
                        .parent()
                        .filter(|folder| folder.is_dir())
                        .ok_or("Profile folder is unavailable")?;
                    cx.open_with_system(folder);
                } else {
                    clipboard::copy(window, path.to_str().ok_or("Invalid profile path")?)?;
                    self.message = "Copied profile path".into();
                }
                Ok(())
            }
            "StorageUI:review" => {
                self.storage_settings_refresh();
                self.act("Restore backup", 0, window, cx)
            }
            _ => Err("Unknown storage action".into()),
        }
    }
}
