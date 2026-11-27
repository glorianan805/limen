use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use limen_core::{QualificationEvidence, QualificationStore};
use std::{
    fs,
    io::{self, Read},
    path::PathBuf,
};

#[derive(Debug, Parser)]
#[command(about = "Persist and inspect typed Limen qualification evidence")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Validate one evidence record without writing it.
    Validate {
        #[arg(long)]
        input: Option<PathBuf>,
    },
    /// Atomically persist one evidence record in `QualificationStore`.
    Write {
        #[arg(long, conflicts_with = "application_support_root")]
        workspace_root: Option<PathBuf>,
        #[arg(long, conflicts_with = "workspace_root")]
        application_support_root: Option<PathBuf>,
        #[arg(long)]
        input: Option<PathBuf>,
    },
    /// Load all evidence for one exact title/build/configuration tuple.
    Load {
        #[arg(long, conflicts_with = "application_support_root")]
        workspace_root: Option<PathBuf>,
        #[arg(long, conflicts_with = "workspace_root")]
        application_support_root: Option<PathBuf>,
        #[arg(long)]
        title_id: String,
        #[arg(long)]
        game_build: String,
        #[arg(long)]
        configuration_id: String,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Validate { input } => {
            let evidence = read_evidence(input)?;
            if !evidence.is_self_consistent() {
                bail!("qualification evidence is internally inconsistent");
            }
            println!("valid");
        }
        Command::Write {
            workspace_root,
            application_support_root,
            input,
        } => {
            let evidence = read_evidence(input)?;
            let store = open_store(workspace_root, application_support_root)?;
            store.save(&evidence)?;
            println!(
                "saved\t{}\t{}\t{}\t{}",
                evidence.title_id,
                evidence.game_build,
                evidence.configuration_id,
                serde_json::to_string(&evidence.outcome)?
            );
        }
        Command::Load {
            workspace_root,
            application_support_root,
            title_id,
            game_build,
            configuration_id,
        } => {
            let store = open_store(workspace_root, application_support_root)?;
            let evidence = store.load(&title_id, &game_build, &configuration_id)?;
            println!("{}", serde_json::to_string_pretty(&evidence)?);
        }
    }
    Ok(())
}

fn read_evidence(path: Option<PathBuf>) -> Result<QualificationEvidence> {
    let source = if let Some(path) = path {
        fs::read(&path).with_context(|| format!("could not read {}", path.display()))?
    } else {
        let mut source = Vec::new();
        io::stdin()
            .read_to_end(&mut source)
            .context("could not read qualification evidence from stdin")?;
        source
    };
    serde_json::from_slice(&source).context("invalid QualificationEvidence JSON")
}

fn open_store(
    workspace_root: Option<PathBuf>,
    application_support_root: Option<PathBuf>,
) -> Result<QualificationStore> {
    match (workspace_root, application_support_root) {
        (Some(root), None) => Ok(QualificationStore::for_development_checkout(root)?),
        (None, Some(root)) => Ok(QualificationStore::for_application_support(root)?),
        (None, None) => bail!("one of --workspace-root or --application-support-root is required"),
        (Some(_), Some(_)) => unreachable!("clap rejects conflicting store roots"),
    }
}
