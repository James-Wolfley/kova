use super::*;
use crate::brain_project::BUNDLED_SKILLS;
use anyhow::{Context, Result, ensure};
use kova_core::KovaConfig;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Read,
};

const CSV_HEADER: [&str; 4] = [
    "Term (required)",
    "Sounds like",
    "Long form of the term (for acronyms)",
    "Definition and context",
];
fn read_terms(path: &Path) -> Result<Vec<VocabEntry>> {
    let meta = path.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 1024 * 1024,
        "Choose a CSV file up to 1 MB"
    );
    let mut terms = Vec::new();
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .has_headers(false)
        .trim(csv::Trim::All)
        .from_path(path)?;
    for (i, row) in reader.records().enumerate() {
        let row = row?;
        let term = row.get(0).unwrap_or_default();
        if term.is_empty()
            || i == 0
                && ["term", "term (required)"]
                    .iter()
                    .any(|v| term.eq_ignore_ascii_case(v))
        {
            continue;
        }
        let aliases = row
            .get(1)
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(String::from)
            .collect();
        merge(
            &mut terms,
            VocabEntry {
                term: term.into(),
                sounds_like: aliases,
            },
            true,
        );
    }
    ensure!(!terms.is_empty(), "No terms found in this CSV");
    Ok(terms)
}
pub(super) fn merge(terms: &mut Vec<VocabEntry>, entry: VocabEntry, update: bool) {
    if let Some(existing) = terms
        .iter_mut()
        .find(|v| v.term.eq_ignore_ascii_case(&entry.term))
    {
        if update {
            for alias in entry.sounds_like {
                if !existing
                    .sounds_like
                    .iter()
                    .any(|v| v.eq_ignore_ascii_case(&alias))
                {
                    existing.sounds_like.push(alias);
                }
            }
        }
    } else {
        terms.push(entry);
    }
}
fn write_terms(path: &Path, terms: &[VocabEntry]) -> Result<()> {
    ensure!(
        !terms
            .iter()
            .flat_map(|v| &v.sounds_like)
            .any(|alias| alias.contains(',')),
        "Hex CSV cannot represent a spelling containing a comma. Edit the spelling first."
    );
    let mut out = csv::Writer::from_path(path)?;
    out.write_record(CSV_HEADER)?;
    for v in terms {
        out.write_record([&v.term, &v.sounds_like.join(", "), "", ""])?;
    }
    out.flush()?;
    Ok(())
}

#[derive(Default)]
pub(super) struct Library {
    pub filter: TextEdit,
    pub selected: HashSet<String>,
    pub editing: Option<String>,
    terms: Vec<VocabEntry>,
    skills: Vec<Skill>,
    preview: Option<Package>,
    viewing: Option<String>,
    pub(super) edit: Option<(PathBuf, TextEdit)>,
}
struct Skill {
    id: String,
    path: PathBuf,
    description: String,
    personal: bool,
    enabled: bool,
}
#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub(super) struct Package {
    id: String,
    files: BTreeMap<PathBuf, Vec<u8>>,
}
fn root(cfg: &KovaConfig) -> PathBuf {
    cfg.brain.project_dir.join(".opencode/skills")
}
fn description(text: &str) -> String {
    text.lines()
        .find_map(|l| l.strip_prefix("description:"))
        .unwrap_or("")
        .trim()
        .trim_matches(['\'', '"'])
        .into()
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.split('-').all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}
fn checked_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|p| matches!(p, std::path::Component::Normal(_)))
        && !path.to_string_lossy().contains('\\')
}
// Only directories created by this import are rolled back if saving preferences fails.
pub(super) struct InstalledSkills(Vec<PathBuf>);
impl InstalledSkills {
    pub fn commit(mut self) {
        self.0.clear();
    }
}
impl Drop for InstalledSkills {
    fn drop(&mut self) {
        for dir in &self.0 {
            let _ = fs::remove_dir_all(dir);
        }
    }
}
impl Package {
    pub fn personal(cfg: &KovaConfig) -> Result<Vec<Self>> {
        let dir = root(cfg).join("personal");
        if !dir.try_exists()? {
            return Ok(vec![]);
        }
        ensure!(
            !dir.is_symlink() && !root(cfg).is_symlink(),
            "Choose a local skills directory"
        );
        let mut packages = vec![];
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            ensure!(
                !entry.file_type()?.is_symlink(),
                "Cannot back up a linked skill"
            );
            if entry.file_type()?.is_dir() && entry.path().join("SKILL.md").try_exists()? {
                packages.push(
                    Self::open(&entry.path())
                        .with_context(|| format!("Cannot back up {}", entry.path().display()))?,
                );
            }
        }
        Ok(packages)
    }
    pub fn restore_all(cfg: &KovaConfig, packages: &[Self]) -> Result<InstalledSkills> {
        let mut ids = HashSet::new();
        let mut pending = InstalledSkills(vec![]);
        for p in packages {
            p.validate()?;
            ensure!(
                ids.insert(&p.id) && !root(cfg).join("personal").join(&p.id).try_exists()?,
                "Skill '{}' already exists",
                p.id
            );
        }
        for p in packages {
            p.install(cfg)?;
            pending.0.push(root(cfg).join("personal").join(&p.id));
        }
        Ok(pending)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            valid_id(&self.id) && !BUNDLED_SKILLS.iter().any(|(id, _)| id == &self.id),
            "Choose a unique lowercase skill ID, using hyphens between words"
        );
        ensure!(
            self.files.len() <= 256
                && self.files.values().map(Vec::len).sum::<usize>() <= 16 * 1024 * 1024,
            "Skill exceeds 256 files or 16 MB"
        );
        for key in self.files.keys() {
            ensure!(checked_relative(key), "Invalid path in skill");
            ensure!(
                key == Path::new("SKILL.md")
                    || !key
                        .file_name()
                        .is_some_and(|v| v.eq_ignore_ascii_case("SKILL.md")
                            || v.eq_ignore_ascii_case("SKILL.md.disabled")),
                "Only one skill manifest is allowed"
            );
        }
        let source = self
            .files
            .get(Path::new("SKILL.md"))
            .context("Missing SKILL.md")?;
        ensure!(
            !std::str::from_utf8(source)?.trim().is_empty(),
            "Empty SKILL.md"
        );
        Ok(())
    }
    fn open(path: &Path) -> Result<Self> {
        let mut files = BTreeMap::new();
        let mut budget = 16 * 1024 * 1024u64;
        let mut add = |key: PathBuf, source: &mut dyn Read| -> Result<()> {
            ensure!(
                checked_relative(&key) && files.len() < 256,
                "Invalid or excessive skill files"
            );
            let mut bytes = vec![];
            source.take(budget + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() as u64 <= budget, "Skill exceeds 16 MB");
            budget -= bytes.len() as u64;
            ensure!(files.insert(key, bytes).is_none(), "Duplicate file");
            Ok(())
        };
        let mut id = path
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        if path.is_dir() {
            id = path
                .file_name()
                .context("Missing folder name")?
                .to_string_lossy()
                .into_owned();
            let mut dirs = vec![path.to_owned()];
            while let Some(dir) = dirs.pop() {
                for entry in fs::read_dir(dir)? {
                    let e = entry?;
                    let sub = e.path();
                    let rel = sub.strip_prefix(path)?;
                    ensure!(
                        rel.components().count() <= 12,
                        "Skill folders nested too deeply"
                    );
                    if e.file_type()?.is_dir() {
                        dirs.push(sub);
                    } else {
                        ensure!(
                            e.file_type()?.is_file(),
                            "Links and special files aren't supported"
                        );
                        add(rel.into(), &mut fs::File::open(sub)?)?;
                    }
                }
            }
        } else if path.is_file() && path.extension().is_some_and(|x| x == "skill") {
            let mut archive = zip::ZipArchive::new(fs::File::open(path)?)?;
            ensure!(archive.len() <= 512, "Archive has too many entries");
            for i in 0..archive.len() {
                let mut item = archive.by_index(i)?;
                if item.is_dir() {
                    continue;
                }
                ensure!(!item.is_symlink(), "Symlinks are not supported");
                let key = PathBuf::from(item.name()?.as_ref());
                add(key, &mut item)?;
            }
            if !files.contains_key(Path::new("SKILL.md")) {
                let prefix = files
                    .keys()
                    .find(|p| p.ends_with("SKILL.md"))
                    .and_then(|p| p.parent())
                    .context("Missing SKILL.md")?
                    .to_owned();
                id = prefix
                    .file_name()
                    .context("Missing skill folder")?
                    .to_string_lossy()
                    .into_owned();
                files = files
                    .into_iter()
                    .map(|(p, v)| Ok((p.strip_prefix(&prefix)?.to_owned(), v)))
                    .collect::<Result<_>>()?;
            }
        } else {
            ensure!(
                path.is_file() && path.ends_with("SKILL.md"),
                "Choose SKILL.md, a folder or a .skill archive"
            );
            add("SKILL.md".into(), &mut fs::File::open(path)?)?;
            let name = std::str::from_utf8(&files[Path::new("SKILL.md")])?
                .lines()
                .find_map(|line| line.strip_prefix("name:"))
                .unwrap_or_default()
                .trim();
            id = if valid_id(name) {
                name.into()
            } else {
                path.parent()
                    .and_then(|p| p.file_name())
                    .context("Missing skill name")?
                    .to_string_lossy()
                    .into_owned()
            };
        }
        let package = Self { id, files };
        package.validate()?;
        Ok(package)
    }
    pub fn install(&self, cfg: &KovaConfig) -> Result<()> {
        self.validate()?;
        let personal = root(cfg).join("personal");
        fs::create_dir_all(&personal)?;
        ensure!(
            !personal.is_symlink() && !root(cfg).is_symlink(),
            "Choose a local skills directory"
        );
        let dir = personal.join(&self.id);
        fs::create_dir(&dir).context("A personal skill with that name may already exist")?;
        let result = (|| -> Result<()> {
            for (key, data) in &self.files {
                if key == Path::new("SKILL.md") {
                    continue;
                }
                let path = dir.join(key);
                fs::create_dir_all(path.parent().unwrap())?;
                fs::write(path, data)?;
            }
            fs::write(dir.join("SKILL.md"), &self.files[Path::new("SKILL.md")])?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(dir);
        }
        result
    }
}
impl Library {
    pub fn enabled_count(&self) -> usize {
        self.skills.iter().filter(|s| s.enabled).count()
    }
    pub fn refresh(&mut self, cfg: &KovaConfig) {
        self.skills.clear();
        for personal in [false, true] {
            let dir = if personal {
                root(cfg).join("personal")
            } else {
                root(cfg)
            };
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let id = entry.file_name().to_string_lossy().into_owned();
                if !entry.file_type().is_ok_and(|t| t.is_dir())
                    || !personal && !BUNDLED_SKILLS.iter().any(|(n, _)| *n == id)
                {
                    continue;
                }
                let mut path = entry.path().join("SKILL.md");
                let enabled = path.is_file();
                if !enabled {
                    path = entry.path().join("SKILL.md.disabled");
                }
                if path.is_symlink() {
                    continue;
                }
                if let Ok(raw) = fs::read_to_string(&path) {
                    self.skills.push(Skill {
                        id,
                        path,
                        description: description(&raw),
                        personal,
                        enabled,
                    });
                }
            }
        }
        self.skills.sort_by(|a, b| a.id.cmp(&b.id));
    }
}

pub(super) fn dialog(
    s: &mut UiState,
    res: rune::FileDialogResult,
    action: impl FnOnce(&mut UiState, &Path) -> Result<()>,
) {
    let result = match res {
        Ok(Some(path)) => action(s, &path),
        Ok(None) => return,
        Err(e) => Err(anyhow::anyhow!("{e}")),
    };
    if let Err(e) = result {
        s.notice = Some((format!("{e:#}"), true));
    }
}
fn preview_skill(s: &mut UiState, path: &Path) -> Result<()> {
    s.panel.library.preview = Some(Package::open(path)?);
    Ok(())
}
pub(super) fn skills_page(state: &UiState, k: &Kit, mut page: El) -> El {
    let lib = &state.panel.library;
    let import = row()
        .gap(8.)
        .child(
            Button::new("Import skill")
                .variant(ButtonVariant::Contrast)
                .on_press(|_: &mut UiState, tx: &mut Tx| {
                    tx.open_file(Default::default(), |s: &mut UiState, r, _| {
                        dialog(s, r, preview_skill)
                    })
                })
                .build(k),
        )
        .child(
            Button::new("Import folder")
                .on_press(|_: &mut UiState, tx: &mut Tx| {
                    tx.open_folder(Default::default(), |s: &mut UiState, r, _| {
                        dialog(s, r, preview_skill)
                    })
                })
                .build(k),
        )
        .child(
            Button::new("Refresh")
                .on_press(|s: &mut UiState| s.panel.library.refresh(&s.snapshot.config))
                .build(k),
        );
    page = page
        .child(page_header(
            "Skills",
            "Drop a SKILL.md, skill folder or .skill archive here to preview it.",
            k,
        ))
        .child(import)
        .on_drop_files(|s: &mut UiState, paths, _| {
            if let Some(path) = paths.first() {
                dialog(s, Ok(Some(path.clone())), preview_skill)
            }
        });
    if let Some(p) = &lib.preview {
        let source = String::from_utf8_lossy(&p.files[Path::new("SKILL.md")]);
        page = page.child(section_card(
            &format!("Import {} · {} files", p.id, p.files.len()),
            vec![
                hint(&source, k),
                row()
                    .gap(8.)
                    .child(
                        Button::new("Import")
                            .on_press(|s: &mut UiState| {
                                if let Some(p) = s.panel.library.preview.take() {
                                    if let Err(e) = p.install(&s.snapshot.config) {
                                        s.notice = Some((format!("{e:#}"), true));
                                    }
                                    s.panel.library.refresh(&s.snapshot.config);
                                }
                            })
                            .build(k),
                    )
                    .child(
                        Button::new("Cancel")
                            .on_press(|s: &mut UiState| s.panel.library.preview = None)
                            .build(k),
                    ),
            ],
            k,
        ));
    }
    if let Some((_, edit)) = &lib.edit {
        page = page
            .child(
                rune_kit::TextArea::new(edit)
                    .width(None)
                    .rows(12)
                    .scroll_bar(true)
                    .return_inserts_newline(true)
                    .on_edit(|s: &mut UiState| &mut s.panel.library.edit.as_mut().unwrap().1)
                    .build(k),
            )
            .child(
                row()
                    .gap(6.)
                    .child(
                        Button::new("Save")
                            .on_press(|s: &mut UiState| {
                                if let Some((path, edit)) = &s.panel.library.edit {
                                    if edit.text.trim().is_empty() {
                                        s.notice = Some(("Skill cannot be empty".into(), true));
                                        return;
                                    }
                                    if !path.is_file() || path.is_symlink() {
                                        s.notice =
                                            Some(("Skill moved. Reopen the editor.".into(), true));
                                        return;
                                    }
                                    if let Err(err) = fs::write(path, &edit.text) {
                                        s.notice = Some((err.to_string(), true));
                                        return;
                                    }
                                    s.panel.library.edit = None;
                                    s.panel.library.refresh(&s.snapshot.config);
                                }
                            })
                            .build(k),
                    )
                    .child(
                        Button::new("Cancel")
                            .on_press(|s: &mut UiState| s.panel.library.edit = None)
                            .build(k),
                    ),
            );
    }
    for personal in [false, true] {
        let mut rows = vec![];
        for skill in lib.skills.iter().filter(|v| v.personal == personal) {
            let path = skill.path.clone();
            let enabled = skill.enabled;
            let mut controls = row().gap(6.).center_y().child(
                Switch::new(enabled)
                    .label(&skill.id)
                    .hide_label()
                    .on_toggle(move |s: &mut UiState| {
                        let target = path.with_file_name(if enabled {
                            "SKILL.md.disabled"
                        } else {
                            "SKILL.md"
                        });
                        if target.symlink_metadata().is_ok() {
                            s.notice = Some(("Destination already exists".into(), true));
                            return;
                        }
                        if let Err(e) = fs::rename(&path, target) {
                            s.notice = Some((e.to_string(), true));
                        }
                        s.panel.library.refresh(&s.snapshot.config);
                    })
                    .build(k),
            );
            let id = skill.id.clone();
            let viewing = lib.viewing.as_ref() == Some(&id);
            controls = controls.child(
                Button::new(if viewing { "Close" } else { "View" })
                    .on_press(move |s: &mut UiState| {
                        s.panel.library.viewing = (!viewing).then(|| id.clone())
                    })
                    .build(k),
            );
            let mut block =
                col()
                    .gap(8.)
                    .child(setting_row(&skill.id, &skill.description, controls, k));
            if viewing {
                let path = skill.path.clone();
                if let Ok(raw) = fs::read_to_string(&path) {
                    block = block.child(hint(&raw, k));
                }
                if personal {
                    let dir = path.parent().unwrap().to_owned();
                    block = block.child(
                        row()
                            .gap(8.)
                            .child(
                                Button::new("Edit")
                                    .on_press(move |s: &mut UiState| {
                                        if let Ok(raw) = fs::read_to_string(&path) {
                                            s.panel.library.edit =
                                                Some((path.clone(), TextEdit::new(raw)));
                                        }
                                    })
                                    .build(k),
                            )
                            .child(
                                Button::new("Remove skill")
                                    .variant(ButtonVariant::Danger)
                                    .on_press(move |s: &mut UiState| {
                                        let trash = s
                                            .snapshot
                                            .config
                                            .brain
                                            .project_dir
                                            .join(".kova-removed");
                                        let result = fs::create_dir_all(&trash).and_then(|_| {
                                            fs::rename(&dir, trash.join(dir.file_name().unwrap()))
                                        });
                                        if let Err(e) = result {
                                            s.notice = Some((e.to_string(), true));
                                        }
                                        s.panel.library.edit = None;
                                        s.panel.library.refresh(&s.snapshot.config);
                                    })
                                    .build(k),
                            ),
                    );
                }
            }
            rows.push(block);
        }
        if rows.is_empty() {
            rows.push(hint("No skills here yet.", k));
        }
        page = page.child(section_card(
            if personal { "Personal" } else { "Bundled" },
            rows,
            k,
        ));
    }
    page
}

fn preview_csv(s: &mut UiState, path: &Path) -> Result<()> {
    s.panel.library.terms = read_terms(path)?;
    Ok(())
}
pub(super) fn vocabulary_tools(state: &UiState, k: &Kit, mut page: El) -> El {
    let lib = &state.panel.library;
    page = page
        .on_drop_files(|s: &mut UiState, paths, _| {
            if let Some(p) = paths.first() {
                dialog(s, Ok(Some(p.clone())), preview_csv)
            }
        })
        .child(
            row()
                .gap(8.)
                .child(
                    TextInput::new(&lib.filter)
                        .placeholder("Search terms or drop a CSV")
                        .on_edit(|s: &mut UiState| &mut s.panel.library.filter)
                        .build(k)
                        .grow(1.),
                )
                .child(
                    Button::new("Import CSV")
                        .on_press(|_: &mut UiState, tx: &mut Tx| {
                            tx.open_file(Default::default(), |s: &mut UiState, r, _| {
                                dialog(s, r, preview_csv)
                            })
                        })
                        .build(k),
                )
                .child(
                    Button::new("Export CSV")
                        .on_press(|_: &mut UiState, tx: &mut Tx| {
                            tx.save_file(Default::default(), |s: &mut UiState, r, _| {
                                dialog(s, r, |s, p| write_terms(p, &s.snapshot.config.vocabulary))
                            })
                        })
                        .build(k),
                ),
        );
    if !lib.terms.is_empty() {
        let duplicates = lib
            .terms
            .iter()
            .filter(|t| {
                state
                    .snapshot
                    .config
                    .vocabulary
                    .iter()
                    .any(|v| v.term.eq_ignore_ascii_case(&t.term))
            })
            .count();
        let preview = lib
            .terms
            .iter()
            .take(8)
            .map(|t| format!("{} ← {}", t.term, t.sounds_like.join(", ")))
            .collect::<Vec<_>>()
            .join("\n");
        let mut actions = row().gap(8.);
        for update in [true, false] {
            actions = actions.child(
                Button::new(if update {
                    "Merge spellings"
                } else {
                    "Skip duplicates"
                })
                .on_press(move |s: &mut UiState| {
                    let mut config = s.snapshot.config.clone();
                    for t in s.panel.library.terms.drain(..) {
                        merge(&mut config.vocabulary, t, update);
                    }
                    s.send(ControlRequest::UpdateConfig { config });
                })
                .build(k),
            );
        }
        page = page.child(section_card(
            &format!("{} terms · {duplicates} existing", lib.terms.len()),
            vec![
                hint(&preview, k),
                actions.child(
                    Button::new("Cancel")
                        .on_press(|s: &mut UiState| s.panel.library.terms.clear())
                        .build(k),
                ),
            ],
            k,
        ));
    }
    if !lib.selected.is_empty() {
        page = page.child(
            Button::new(format!("Delete {} selected", lib.selected.len()))
                .variant(ButtonVariant::Danger)
                .on_press(|s: &mut UiState| {
                    let mut config = s.snapshot.config.clone();
                    config
                        .vocabulary
                        .retain(|v| !s.panel.library.selected.contains(&v.term));
                    s.panel.library.selected.clear();
                    s.send(ControlRequest::UpdateConfig { config });
                })
                .build(k),
        );
    }
    page
}

#[test]
fn hex_csv_round_trip_and_duplicate_handling() {
    let path = std::env::temp_dir().join(format!("kova-terms-{}.csv", std::process::id()));
    fs::write(&path,"\u{feff}Term (required),Sounds like,Long form of the term (for acronyms),Definition and context\r\nKova,\"cova, cobra\",,\r\nKOVA,\"cobra, nova\",,\r\n").unwrap();
    let entries = read_terms(&path).unwrap();
    assert_eq!(entries[0].sounds_like, ["cova", "cobra", "nova"]);
    write_terms(&path, &entries).unwrap();
    assert_eq!(read_terms(&path).unwrap(), entries);
    fs::remove_file(path).unwrap();
}

#[test]
fn restore_rejects_conflicts_nested_manifests_and_rolls_back() {
    let mut cfg = KovaConfig::default();
    cfg.brain.project_dir =
        std::env::temp_dir().join(format!("kova-restore-{}", std::process::id()));
    fs::create_dir(&cfg.brain.project_dir).unwrap();
    let first = Package {
        id: "one".into(),
        files: BTreeMap::from([("SKILL.md".into(), b"first".to_vec())]),
    };
    let mut second = first.clone();
    second.id = "two".into();
    second
        .files
        .insert("extra/SKILL.md".into(), b"nested".to_vec());
    assert!(second.validate().is_err());
    second.files.remove(Path::new("extra/SKILL.md"));
    second.install(&cfg).unwrap();
    assert!(Package::restore_all(&cfg, &[first.clone(), second]).is_err());
    let guard = Package::restore_all(&cfg, &[first]).unwrap();
    assert_eq!(Package::personal(&cfg).unwrap().len(), 2);
    drop(guard);
    assert_eq!(Package::personal(&cfg).unwrap()[0].id, "two");
    fs::remove_dir_all(cfg.brain.project_dir).unwrap();
}
