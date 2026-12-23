//! Keeps one board's KiCad project from being written over by another board.
//!
//! `pcb` updates whatever single KiCad project a folder holds, so a second board
//! that names the same folder would replace the first one's files. Embedr desktop
//! applies the same rule before it calls `pcb` (`layoutFolderProblem` in
//! `src/shared/pcbLayoutPath.mjs`); keep their decisions the same.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use pcb_layout::utils::discover_kicad_files;
use pcb_zen_core::{DefaultFileProvider, EvalOutput, workspace::get_workspace_info};
use starlark::collections::SmallMap;

use crate::build::{BuildEvalState, resolve_root_path_property};
use crate::file_walker::collect_zen_files;
use crate::migrate::kicad_projects::{DeclaredProject, declared_project};

/// A source and the KiCad project it declares.
struct Board {
    source: PathBuf,
    name: Option<String>,
}

impl Board {
    fn matches(&self, name: &str) -> u8 {
        2 * u8::from(self.name.as_deref() == Some(name))
            + u8::from(self.source.file_stem() == Some(OsStr::new(name)))
    }
}

/// Fail when a folder this design is about to write belongs to another board.
/// `properties` names what will be written: `layout_path`, `schematic_path`.
///
/// The owner is the board the KiCad project is named after, else the one its
/// `PCB_NAME` (written by every layout) names; a board is known by its declared
/// name, then its source file name. A copied source that keeps the name leaves a
/// tie, which goes to the workspace's own board. A board alone in its folder may
/// be renamed freely, but files that name none of several boards could be any
/// board's, so nobody writes over them.
pub(crate) fn require_own_project(
    zen: &Path,
    design: &EvalOutput,
    properties: &[&str],
    offline: bool,
) -> Result<()> {
    let mut folders: Vec<PathBuf> = properties
        .iter()
        .filter_map(|property| resolve_root_path_property(design, property))
        .collect();
    folders.dedup();
    for folder in folders {
        require_own_folder(zen, &folder, project_name(design), offline)?;
    }
    Ok(())
}

fn require_own_folder(
    zen: &Path,
    folder: &Path,
    name: Option<String>,
    offline: bool,
) -> Result<()> {
    // A folder that does not exist, or holds no board, is free.
    let Ok(folder) = folder.canonicalize() else {
        return Ok(());
    };
    let Some(existing) = existing_project(&folder)? else {
        return Ok(());
    };
    let mut names = vec![stem(&existing)];
    names.extend(recorded_name(&existing));

    let source = zen.canonicalize()?;
    let workspace = get_workspace_info(&DefaultFileProvider::new(), &source)?;
    let mut boards = vec![Board {
        source: source.clone(),
        name,
    }];
    let recognised = names.iter().any(|name| boards[0].matches(name) > 0);
    let mut unreadable = Vec::new();
    for file in workspace_sources(&workspace.root, &source)? {
        if file == source {
            continue;
        }
        let declared = declared_project(&file).unwrap_or(DeclaredProject::None);
        let declared = match declared {
            // Declared inside a function or an `if`, or in a source that does not parse.
            DeclaredProject::None if mentions_project(&file) => DeclaredProject::Computed,
            // Not simply relative to the file, such as a package URI.
            DeclaredProject::Literal { path, .. }
                if path.starts_with(['/', '@']) || path.contains([':', '\\']) =>
            {
                DeclaredProject::Computed
            }
            declared => declared,
        };
        let (folders, name) = match declared {
            DeclaredProject::Literal { path, name } => {
                let parent = file.parent().unwrap_or(Path::new(""));
                (vec![parent.join(path)], Some(name))
            }
            // A helper may declare the board. That matters only when the files
            // are not this board's.
            DeclaredProject::None if recognised => continue,
            declared => match evaluate(&file, offline) {
                Some(project) => project,
                None => {
                    if declared == DeclaredProject::Computed {
                        unreadable.push(file);
                    }
                    continue;
                }
            },
        };
        if folders
            .iter()
            .any(|other| other.canonicalize().is_ok_and(|other| other == folder))
        {
            boards.push(Board { source: file, name });
        }
    }

    let show = |path: &Path| {
        path.strip_prefix(&workspace.root)
            .unwrap_or(path)
            .display()
            .to_string()
    };
    if boards.len() == 1 {
        if !recognised && let Some(file) = unreadable.first() {
            bail!(
                "Folder {} holds {}, which is not named after {}, and {} could not be read to tell whether it is that board's. Nothing was written. Fix {} and run this again{}.",
                show(&folder),
                file_name(&existing),
                show(&source),
                show(file),
                show(file),
                rename_advice(&existing, &boards[0]).unwrap_or_default(),
            );
        }
        return Ok(());
    }

    let best = names.iter().find_map(|name| {
        let score = boards.iter().map(|board| board.matches(name)).max()?;
        (score > 0).then_some((name, score))
    });
    let candidates: Vec<&Board> = match best {
        Some((name, score)) => boards
            .iter()
            .filter(|board| board.matches(name) == score)
            .collect(),
        None => Vec::new(),
    };
    let primary = workspace
        .config
        .as_ref()
        .and_then(|config| config.board.as_ref()?.path.as_ref())
        .and_then(|path| workspace.root.join(path).canonicalize().ok());
    let owner = match candidates.as_slice() {
        [owner] => Some(*owner),
        tied => tied
            .iter()
            .copied()
            .find(|board| Some(&board.source) == primary.as_ref()),
    };
    if owner.is_some_and(|owner| owner.source == source) {
        return Ok(());
    }
    let other = owner.unwrap_or_else(|| {
        candidates
            .iter()
            .copied()
            .find(|board| board.source != source)
            .unwrap_or(&boards[1])
    });
    let claim = match owner {
        Some(_) => format!("belongs to {}", show(&other.source)),
        None => format!(
            "is also used by {}, and its files do not show which board they belong to",
            show(&other.source)
        ),
    };
    bail!(
        "Folder {} {claim}: writing {} there would overwrite {}. Nothing was written. Give each board its own folder, such as \"layout-{}\" for {}. If these files are {}'s board, change the folder in {} instead{}.",
        show(&folder),
        show(&source),
        file_name(&existing.with_extension("kicad_pcb")),
        stem(&source),
        show(&source),
        show(&source),
        show(&other.source),
        rename_advice(&existing, &boards[0]).unwrap_or_default(),
    )
}

fn mentions_project(source: &Path) -> bool {
    std::fs::read_to_string(source).is_ok_and(|source| {
        ["Board(", "Project(", "Layout("]
            .iter()
            .any(|call| source.contains(call))
    })
}

/// How to make the folder's files `board`'s: name them after it, unless they are.
fn rename_advice(existing: &Path, board: &Board) -> Option<String> {
    let from = stem(existing);
    let to = board.name.clone().unwrap_or_else(|| stem(&board.source));
    (from != to).then(|| format!(", or rename its {from}.kicad_* files to {to}.kicad_*"))
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The folder's KiCad project, or a board left without one.
fn existing_project(folder: &Path) -> Result<Option<PathBuf>> {
    if let Some(files) = discover_kicad_files(folder)? {
        return Ok(Some(files.kicad_pro));
    }
    let mut boards: Vec<PathBuf> = std::fs::read_dir(folder)?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension() == Some(OsStr::new("kicad_pcb")))
        .filter(|path| !file_name(path).starts_with("_autosave-"))
        .collect();
    boards.sort();
    Ok(boards.into_iter().next())
}

fn recorded_name(project: &Path) -> Option<String> {
    let project = std::fs::read_to_string(project).ok()?;
    let project: serde_json::Value = serde_json::from_str(&project).ok()?;
    let name = project.pointer("/text_variables/PCB_NAME")?.as_str()?;
    Some(name.to_string())
}

/// Every source of the workspace; for a file outside any workspace, only the
/// ones beside it.
fn workspace_sources(root: &Path, source: &Path) -> Result<Vec<PathBuf>> {
    let files = if root.join("pcb.toml").is_file() {
        collect_zen_files(&[root])?
    } else {
        std::fs::read_dir(source.parent().unwrap_or(root))?
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| path.is_file() && path.extension() == Some(OsStr::new("zen")))
            .collect()
    };
    let mut files: Vec<PathBuf> = files
        .into_iter()
        .filter_map(|file| file.canonicalize().ok())
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

/// The project folders and name a source declares when evaluated on its own.
fn evaluate(file: &Path, offline: bool) -> Option<(Vec<PathBuf>, Option<String>)> {
    let resolution = crate::resolve::resolve(Some(file), offline).ok()?;
    let output = BuildEvalState::new(resolution)
        .eval(file, SmallMap::new())
        .output?;
    let folders = [pcb_sch::ATTR_LAYOUT_PATH, pcb_sch::ATTR_SCHEMATIC_PATH]
        .iter()
        .filter_map(|property| resolve_root_path_property(&output, property))
        .collect();
    Some((folders, project_name(&output)))
}

fn project_name(output: &EvalOutput) -> Option<String> {
    let properties = output.sch_module().properties();
    ["layout_name", "schematic_name"]
        .iter()
        .find_map(|key| properties.get(*key)?.unpack_str())
        .map(str::to_string)
}
