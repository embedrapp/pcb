use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Args;
use pcb_ipc2581_tools::{LayoutTarget, commands::dfm};
use pcb_ir::geom::{GeometryAccuracy, Resolution};

use crate::layout::LayoutArgs;

pub(crate) const DEFAULT_DFM_PDK: &str = "global";

pub(crate) const DFM_RESOLUTION: Resolution = Resolution {
    tolerance_mm: pcb_ir::geom::tol::REGION_MM,
    accuracy: GeometryAccuracy::micrometres(10),
};

#[derive(Args, Debug)]
#[command(about = "Run DFM checks for a .zen board")]
pub struct DfmArgs {
    /// Path to a .zen, .kicad_pcb, or .kicad_pro file. Checks the saved layout as-is.
    #[arg(value_name = "FILE", value_hint = clap::ValueHint::FilePath)]
    pub file: PathBuf,
    /// Fabrication PDK: standard (US), global (Global), or a TOML path
    #[arg(long, default_value = DEFAULT_DFM_PDK)]
    pub pdk: PathBuf,
    /// Write the full report, a SQLite database, to this path. A JSON summary
    /// is always printed to stdout.
    #[arg(short, long, value_hint = clap::ValueHint::FilePath)]
    pub output: Option<PathBuf>,
    /// Disable network access (offline mode) - only use vendored dependencies
    #[arg(long = "offline")]
    pub offline: bool,
    /// Skip embedding component 3D STEP models in the exported IPC-2581 file
    #[arg(long)]
    pub no_models: bool,
}

pub fn execute(args: DfmArgs) -> Result<()> {
    let options = dfm::CheckOptions {
        pdk: args.pdk.clone(),
        output: args.output.clone(),
        layout_target: LayoutTarget::Board,
    };
    dfm::validate_output(&args.file, &options)?;
    match export_layout(&args) {
        Ok((_tmp, ipc)) => match dfm::execute_check(&ipc, &options, DFM_RESOLUTION)? {
            dfm::CheckOutcome::Passed => Ok(()),
            dfm::CheckOutcome::Failed(err) => Err(err),
        },
        Err(err) => {
            dfm::write_error_report(&args.file, &options, &err)
                .with_context(|| format!("DFM check was incomplete: {err:#}"))?;
            Err(err)
        }
    }
}

fn export_layout(args: &DfmArgs) -> Result<(tempfile::TempDir, PathBuf)> {
    let embed_models = !args.no_models;
    match args.file.extension().and_then(|e| e.to_str()) {
        Some("kicad_pcb") => return export_ipc(&args.file, embed_models),
        Some("kicad_pro") => {
            anyhow::ensure!(
                args.file.is_file(),
                "Project file not found: {}",
                args.file.display()
            );
            return export_ipc(&args.file.with_extension("kicad_pcb"), embed_models);
        }
        _ => {}
    }
    let design = crate::layout::prepare_design(&LayoutArgs {
        file: args.file.clone(),
        no_open: true,
        offline: args.offline,
        no_sync: true,
        ..Default::default()
    })?;
    export_ipc(&saved_layout(&args.file, &design.schematic)?, embed_models)
}

pub(crate) fn saved_layout(zen: &Path, schematic: &pcb_sch::Schematic) -> Result<PathBuf> {
    crate::layout::resolve_existing_layout(zen, schematic)
        .with_context(|| {
            format!(
                "Could not find the existing layout. Run 'pcb layout {}' to generate it.",
                zen.display()
            )
        })?
        .pcb_file_abs
        .with_context(|| format!("{} does not declare a layout", zen.display()))
}

pub(crate) fn export_ipc(
    pcb_file: &Path,
    embed_models: bool,
) -> Result<(tempfile::TempDir, PathBuf)> {
    anyhow::ensure!(
        pcb_file.is_file(),
        "Layout file not found: {}",
        pcb_file.display()
    );
    let tmp = tempfile::tempdir().context("failed to create temporary DFM directory")?;
    let ipc = tmp.path().join("ipc2581.xml");
    export_ipc2581(pcb_file, &ipc, embed_models)?;
    Ok((tmp, ipc))
}

/// Export IPC-2581 with KiCad, then embed the board's local 3D STEP models.
pub(crate) fn export_ipc2581(
    kicad_pcb_path: &Path,
    ipc2581_path: &Path,
    embed_models: bool,
) -> Result<()> {
    pcb_kicad::KiCadCliBuilder::new()
        .command("pcb")
        .subcommand("export")
        .subcommand("ipc2581")
        .arg("--output")
        .arg(ipc2581_path.to_string_lossy())
        .arg("--bom-col-int-id")
        .arg("Path")
        .arg("--bom-col-mfg-pn")
        .arg("Mpn")
        .arg("--bom-col-mfg")
        .arg("Manufacturer")
        .arg(kicad_pcb_path.to_string_lossy())
        .run()
        .context("Failed to generate IPC-2581 file")?;

    if !embed_models {
        return Ok(());
    }

    let ipc_xml = std::fs::read_to_string(ipc2581_path).with_context(|| {
        format!(
            "Failed to read exported IPC-2581 {}",
            ipc2581_path.display()
        )
    })?;
    let kicad_pcb = std::fs::read(kicad_pcb_path)
        .with_context(|| format!("Failed to read KiCad board {}", kicad_pcb_path.display()))?;
    let resolver = pcb_step::cli::ModelResolverArgs {
        project_models: true,
        ..Default::default()
    }
    .build(kicad_pcb_path)
    .unwrap_or_default();

    let embedded =
        pcb_ipc2581_tools::commands::embed_models::embed_models(&ipc_xml, &kicad_pcb, &resolver)
            .context("Failed to embed 3D STEP models into IPC-2581 file")?;
    if embedded.unique_models > 0 {
        std::fs::write(ipc2581_path, embedded.xml.as_bytes()).with_context(|| {
            format!(
                "Failed to write IPC-2581 with embedded models to {}",
                ipc2581_path.display()
            )
        })?;
    }
    for warning in &embedded.warnings {
        eprintln!("warning: {warning}");
    }
    Ok(())
}
