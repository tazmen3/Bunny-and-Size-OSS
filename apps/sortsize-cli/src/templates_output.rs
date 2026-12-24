//! Saved searches of the desktop Atelier, read-only (ADR 0097, E09).
//!
//! The GUI owns the file; the command line lists its templates and replays
//! their `bunny-criteria-v1` expression. Nothing here writes the file.
use clap::{Args, Subcommand};
use sortsize_core::{
    criteria::{self, Expr},
    search_templates::{self, ReadError, Template},
};
use std::{io::Write, path::PathBuf};

#[derive(Args)]
pub(crate) struct Arguments {
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Lister les recherches enregistrées dans l'Atelier, JSONL sur stdout.
    List {
        /// Fichier des modèles ; par défaut celui du profil local.
        #[arg(long)]
        file: Option<PathBuf>,
    },
}

/// Options shared by the commands that replay a template.
#[derive(Args, Default)]
pub(crate) struct Selection {
    /// Rejouer une recherche enregistrée dans l'Atelier (nom, casse ignorée).
    /// Ses critères s'ajoutent en ET aux autres filtres.
    #[arg(long)]
    pub template: Option<String>,
    /// Fichier des modèles ; par défaut celui du profil local.
    #[arg(long, requires = "template")]
    pub templates_file: Option<PathBuf>,
}

fn path(file: Option<PathBuf>) -> Result<PathBuf, Box<dyn std::error::Error>> {
    file.or_else(search_templates::default_path)
        .ok_or_else(|| "emplacement du profil local inconnu ; utiliser --file".into())
}

fn load(path: &std::path::Path) -> Result<Vec<Template>, Box<dyn std::error::Error>> {
    match search_templates::read(path) {
        Ok(templates) => Ok(templates),
        Err(ReadError::Missing) => Ok(Vec::new()),
        Err(error) => Err(format!(
            "{} : {error} ; le fichier n'est pas modifié",
            path.display()
        )
        .into()),
    }
}

impl Selection {
    /// The expression of the chosen template, if any.
    pub(crate) fn criteria(self) -> Result<Option<Expr>, Box<dyn std::error::Error>> {
        let Some(name) = self.template else {
            return Ok(None);
        };
        let file = path(self.templates_file)?;
        let templates = load(&file)?;
        search_templates::find(&templates, &name)
            .map(|t| Some(t.criteria.clone()))
            .ok_or_else(|| format!("aucune recherche enregistrée nommée {name:?}").into())
    }
}

pub(crate) fn run(a: Arguments) -> Result<u8, Box<dyn std::error::Error>> {
    let Operation::List { file } = a.operation;
    let file = path(file)?;
    let templates = load(&file)?;
    let mut out = std::io::stdout().lock();
    let mut line = |value: serde_json::Value| -> std::io::Result<()> {
        serde_json::to_writer(&mut out, &value)?;
        writeln!(out)
    };
    line(serde_json::json!({
        "templates_schema": 1, "record": "header",
        "format": search_templates::FORMAT,
        "file": sortsize_core::NativePath::from(file.as_path()),
        "templates": templates.len(),
    }))?;
    for t in &templates {
        let document: serde_json::Value = serde_json::from_str(&criteria::to_json(&t.criteria))?;
        line(serde_json::json!({
            "templates_schema": 1, "record": "template",
            "name": t.name, "criteria": document,
        }))?;
    }
    out.flush()?;
    Ok(0)
}
