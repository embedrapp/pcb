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
use crate::migrate::kicad_projects::declared_projects;

/// A source and the names it gives the KiCad project it declares.
struct Board {
    source: PathBuf,
    names: Vec<String>,
}

impl Board {
    fn matches(&self, name: &str) -> u8 {
        2 * u8::from(self.names.iter().any(|own| own == name))
            + u8::from(self.source.file_stem() == Some(OsStr::new(name)))
    }

    /// Which of the KiCad project's `names`, strongest first, is this board's.
    fn rank(&self, names: &[String]) -> Option<usize> {
        names.iter().position(|name| self.matches(name) > 0)
    }
}

/// What another source has to do with a folder.
enum Relation {
    None,
    Shares(Board),
    /// Its folder depends on inputs or cannot be read, so it may be this one.
    Unsure {
        board: Board,
        /// It could also give the project a name that `board` does not list.
        any_name: bool,
    },
}

/// Fail when a folder this design is about to write belongs to another board.
/// `properties` names what will be written: `layout_path`, `schematic_path`.
///
/// The owner is the board the KiCad project is named after, else the one its
/// `PCB_NAME` (written by every layout) names; a board is known by its declared
/// name, then its source file name. A copied source that keeps the name leaves a
/// tie, which goes to the workspace's own board. A board alone in its folder may
/// be renamed freely, unless the files are named after a source whose folder
/// depends on its inputs. Files that name none of several boards could be any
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
        let names = projects(design)
            .into_iter()
            .filter(|(other, _)| *other == folder)
            .filter_map(|(_, name)| name)
            .collect();
        require_own_folder(zen, &folder, names, offline)?;
    }
    Ok(())
}

fn require_own_folder(
    zen: &Path,
    folder: &Path,
    own_names: Vec<String>,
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
        names: own_names,
    }];
    let rank = boards[0].rank(&names);
    let mut named = None;
    let mut unsure = None;
    for file in workspace_sources(&workspace.root, &source)? {
        if file == source {
            continue;
        }
        match relation(file, &folder, rank.is_some(), offline) {
            Relation::None => {}
            Relation::Shares(board) => boards.push(board),
            Relation::Unsure { board, any_name } => {
                let other = board.rank(&names);
                if other.is_some_and(|other| rank.is_none_or(|rank| other < rank)) {
                    named.get_or_insert(board);
                } else if any_name && rank.is_none() {
                    unsure.get_or_insert(board);
                }
            }
        }
    }

    let show = |path: &Path| {
        path.strip_prefix(&workspace.root)
            .unwrap_or(path)
            .display()
            .to_string()
    };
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
    // Even then, a source whose folder is not known may have the better claim.
    if boards.len() == 1 || owner.is_some_and(|owner| owner.source == source) {
        let (other, claim) = match (named, unsure) {
            (Some(other), _) => (other, "holds a board named after"),
            (None, Some(other)) => (
                other,
                "holds a board that is not named after it and may belong to",
            ),
            (None, None) => return Ok(()),
        };
        bail!(
            "Folder {} of {} {claim} {}: writing there would overwrite {}. Nothing was written. If these files are {}'s board{}. Otherwise give it its own folder, such as \"layout-{}\".",
            show(&folder),
            show(&source),
            show(&other.source),
            file_name(&existing.with_extension("kicad_pcb")),
            show(&source),
            rename_advice(&existing, &boards[0])
                .unwrap_or_default()
                .replacen(", or", ",", 1),
            stem(&source),
        );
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

fn relation(file: PathBuf, folder: &Path, recognised: bool, offline: bool) -> Relation {
    let is_folder = |path: &Path| path.canonicalize().is_ok_and(|path| path == folder);
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let calls = declared_projects(&file).unwrap_or_default();
    // Without whitespace, so `config ("x")` counts too.
    let code: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .flat_map(|line| line.chars().filter(|char| !char.is_whitespace()))
        .collect();
    // Counts calls inside functions and conditions, and in sources that do not parse.
    let mentions: usize = ["Board(", "Project(", "Layout("]
        .iter()
        .map(|call| code.matches(call).count())
        .sum();
    // A plain path relative to the file, unlike a package URI.
    let literal_folder = |path: &Option<String>| {
        let path = path.as_deref()?;
        let plain = !path.starts_with(['/', '@']) && !path.contains([':', '\\']);
        plain.then(|| file.parent().unwrap_or(Path::new("")).join(path))
    };
    if let [call] = calls.as_slice()
        && mentions == 1
        && let Some(path) = literal_folder(&call.path)
    {
        if !is_folder(&path) {
            return Relation::None;
        }
        if let Some(name) = &call.name {
            let names = vec![name.clone()];
            return Relation::Shares(Board {
                source: file,
                names,
            });
        }
    }
    // A helper may declare the board. That matters only when the files are not
    // the design's own.
    if mentions == 0 && recognised {
        return Relation::None;
    }

    let mut names: Vec<String> = calls.iter().filter_map(|call| call.name.clone()).collect();
    let all_named = calls.len() == mentions && names.len() == mentions;
    let any_name = match evaluate(&file, offline) {
        Some(Evaluation {
            projects,
            takes_config,
        }) => {
            let (here, elsewhere): (Vec<_>, Vec<_>) =
                projects.into_iter().partition(|(path, _)| is_folder(path));
            if !here.is_empty() {
                return Relation::Shares(Board {
                    source: file,
                    names: here.into_iter().filter_map(|(_, name)| name).collect(),
                });
            }
            // Without inputs it always uses the folders just seen, or none.
            if !takes_config || (elsewhere.is_empty() && mentions == 0) {
                return Relation::None;
            }
            names.extend(elsewhere.into_iter().filter_map(|(_, name)| name));
            !all_named
        }
        None => {
            if let Some(call) = calls
                .iter()
                .find(|call| literal_folder(&call.path).is_some_and(|path| is_folder(&path)))
            {
                let names = call.name.iter().cloned().collect();
                return Relation::Shares(Board {
                    source: file,
                    names,
                });
            }
            // A source that takes inputs may be healthy and only lack them here.
            mentions > 0 && !(code.contains("config(") && all_named)
        }
    };
    Relation::Unsure {
        board: Board {
            source: file,
            names,
        },
        any_name,
    }
}

/// How to make the folder's files `board`'s: name them after it, unless they are.
fn rename_advice(existing: &Path, board: &Board) -> Option<String> {
    let from = stem(existing);
    let to = board
        .names
        .first()
        .cloned()
        .unwrap_or_else(|| stem(&board.source));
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

/// The folder and name of each KiCad project a design links.
type Projects = Vec<(PathBuf, Option<String>)>;

struct Evaluation {
    projects: Projects,
    /// Whether `config()` values could change them.
    takes_config: bool,
}

/// Evaluate a source on its own. None when it fails, or needs `config()`
/// values: those read as placeholders, so they would name the wrong folder.
fn evaluate(file: &Path, offline: bool) -> Option<Evaluation> {
    let resolution = crate::resolve::resolve(Some(file), offline).ok()?;
    let result = BuildEvalState::new(resolution).eval(file, SmallMap::new());
    let output = result.output.filter(|_| !result.diagnostics.has_errors())?;
    let mut config = output
        .signature
        .iter()
        .filter(|input| !input.type_info.is_io_type())
        .peekable();
    let takes_config = config.peek().is_some();
    if config.any(|input| input.required) {
        return None;
    }
    Some(Evaluation {
        projects: projects(&output),
        takes_config,
    })
}

/// A layout and a schematic may be separate projects, each with its own name.
fn projects(output: &EvalOutput) -> Projects {
    let properties = output.sch_module().properties();
    [
        (pcb_sch::ATTR_LAYOUT_PATH, "layout_name"),
        (pcb_sch::ATTR_SCHEMATIC_PATH, pcb_sch::ATTR_SCHEMATIC_NAME),
    ]
    .iter()
    .filter_map(|(path, name)| {
        let folder = resolve_root_path_property(output, path)?;
        let name = properties.get(*name).and_then(|name| name.unpack_str());
        Some((folder, name.map(str::to_string)))
    })
    .collect()
}
