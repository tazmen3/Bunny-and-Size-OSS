//! Classeurs Excel des exports (E05, ADR 0102), écrits en flux par
//! `rust_xlsxwriter` : chaque ligne part sur disque dès qu'elle est écrite.
//!
//! Limites d'Excel respectées sans perte silencieuse : au-delà de 1 048 576
//! lignes, la table continue sur une feuille suivante ; une cellule de plus de
//! 32 767 caractères est coupée et comptée. Le texte est toujours écrit comme
//! texte, jamais comme formule.
use rust_xlsxwriter::{Format, Workbook, XlsxError};
use std::{io, path::Path};

/// Lignes d'une feuille, en-tête compris.
const SHEET_ROWS: u32 = 1_048_576;
/// Caractères d'une cellule.
const CELL_CHARS: usize = 32_767;
/// Caractères d'un nom de feuille.
const SHEET_NAME_CHARS: usize = 31;

#[derive(Debug, PartialEq)]
pub(super) enum Cell<'a> {
    Text(&'a str),
    Number(u64),
    /// A byte count, signed for a variation, shown with thousands separators.
    Bytes(i128),
    Empty,
}

pub(super) fn error(error: XlsxError) -> io::Error {
    io::Error::other(error.to_string())
}

/// A workbook of tables, written one after the other.
pub(super) struct Book {
    workbook: Workbook,
    bold: Format,
    bytes: Format,
    names: Vec<String>,
    /// Current table: name, headings, widths, sheet index, next row.
    table: Option<Table>,
    pub truncated_cells: u64,
}

struct Table {
    name: String,
    headings: Vec<String>,
    widths: Vec<f64>,
    sheet: usize,
    part: u32,
    row: u32,
}

impl Book {
    /// `spool`: folder of the temporary files of constant memory mode.
    pub fn new(spool: &Path) -> io::Result<Self> {
        let mut workbook = Workbook::new();
        workbook.set_tempdir(spool).map_err(error)?;
        Ok(Self {
            workbook,
            bold: Format::new().set_bold(),
            bytes: Format::new().set_num_format("#,##0"),
            names: Vec::new(),
            table: None,
            truncated_cells: 0,
        })
    }

    /// Starts a new table on a new sheet, header frozen and filtered.
    pub fn table(&mut self, name: &str, headings: &[&str], widths: &[f64]) -> io::Result<()> {
        self.close_table()?;
        let mut table = Table {
            name: name.to_owned(),
            headings: headings.iter().map(|h| (*h).to_owned()).collect(),
            widths: widths.to_vec(),
            sheet: 0,
            part: 1,
            row: 0,
        };
        self.open_sheet(&mut table)?;
        self.table = Some(table);
        Ok(())
    }

    fn open_sheet(&mut self, table: &mut Table) -> io::Result<()> {
        let base = if table.part == 1 {
            table.name.clone()
        } else {
            format!("{} {}", table.name, table.part)
        };
        let name = self.unique(&base);
        let sheet = self
            .workbook
            .add_worksheet_with_constant_memory()
            .map_err(error)?;
        sheet.set_name(&name).map_err(error)?;
        if !table.headings.is_empty() {
            // Before any row: constant memory mode writes rows immediately.
            sheet.set_freeze_panes(1, 0).map_err(error)?;
        }
        for (col, width) in table.widths.iter().enumerate() {
            sheet.set_column_width(col as u16, *width).map_err(error)?;
        }
        for (col, heading) in table.headings.iter().enumerate() {
            sheet
                .write_string_with_format(0, col as u16, heading, &self.bold)
                .map_err(error)?;
        }
        table.sheet = self.names.len();
        self.names.push(name);
        table.row = u32::from(!table.headings.is_empty());
        Ok(())
    }

    /// Sheet names: at most 31 characters, none of `[]:*?/\`, unique.
    fn unique(&self, base: &str) -> String {
        let clean: String = base
            .chars()
            .map(|c| if "[]:*?/\\".contains(c) { '_' } else { c })
            .collect::<String>()
            .trim_matches('\'')
            .to_owned();
        let clean = if clean.trim().is_empty() {
            "Sheet".to_owned()
        } else {
            clean
        };
        let fit = |text: &str, room: usize| text.chars().take(room).collect::<String>();
        let mut candidate = fit(&clean, SHEET_NAME_CHARS);
        let mut n = 2;
        while self
            .names
            .iter()
            .any(|used| used.to_lowercase() == candidate.to_lowercase())
        {
            let suffix = format!(" ({n})");
            candidate = fit(&clean, SHEET_NAME_CHARS - suffix.chars().count()) + &suffix;
            n += 1;
        }
        candidate
    }

    pub fn row(&mut self, cells: &[Cell<'_>]) -> io::Result<()> {
        let mut table = self
            .table
            .take()
            .ok_or_else(|| io::Error::other("row outside a table"))?;
        if table.row >= SHEET_ROWS {
            self.close_filter(&table)?;
            table.part += 1;
            self.open_sheet(&mut table)?;
        }
        let sheet = self
            .workbook
            .worksheet_from_index(table.sheet)
            .map_err(error)?;
        for (col, cell) in cells.iter().enumerate() {
            let col = col as u16;
            match cell {
                Cell::Text(text) => {
                    if text.chars().count() > CELL_CHARS {
                        self.truncated_cells += 1;
                        let cut: String = text.chars().take(CELL_CHARS).collect();
                        sheet.write_string(table.row, col, cut).map_err(error)?;
                    } else {
                        sheet.write_string(table.row, col, *text).map_err(error)?;
                    }
                }
                // Exact up to 2^53 bytes (8 PiB).
                Cell::Number(n) => {
                    sheet
                        .write_number(table.row, col, *n as f64)
                        .map_err(error)?;
                }
                Cell::Bytes(n) => {
                    sheet
                        .write_number_with_format(table.row, col, *n as f64, &self.bytes)
                        .map_err(error)?;
                }
                Cell::Empty => {}
            }
        }
        table.row += 1;
        self.table = Some(table);
        Ok(())
    }

    fn close_filter(&mut self, table: &Table) -> io::Result<()> {
        if table.headings.is_empty() || table.row < 2 {
            return Ok(());
        }
        let last_col = table.headings.len().saturating_sub(1) as u16;
        self.workbook
            .worksheet_from_index(table.sheet)
            .map_err(error)?
            .autofilter(0, 0, table.row - 1, last_col)
            .map_err(error)?;
        Ok(())
    }

    fn close_table(&mut self) -> io::Result<()> {
        if let Some(table) = self.table.take() {
            self.close_filter(&table)?;
        }
        Ok(())
    }

    pub fn save(mut self, path: &Path) -> io::Result<()> {
        self.close_table()?;
        self.workbook.save(path).map_err(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheet_names_are_cleaned_shortened_and_unique() {
        let t = tempfile::tempdir().unwrap();
        let mut book = Book::new(t.path()).unwrap();
        book.names = vec!["Results".into()];
        assert_eq!(book.unique("results"), "results (2)");
        assert_eq!(book.unique("a/b:c"), "a_b_c");
        assert_eq!(book.unique(&"x".repeat(40)).chars().count(), 31);
        assert_eq!(book.unique("''"), "Sheet");
    }

    #[test]
    fn a_book_is_a_valid_zip_with_one_sheet_per_table() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("book.xlsx");
        let mut book = Book::new(t.path()).unwrap();
        book.table("Results", &["path", "bytes"], &[40.0, 12.0])
            .unwrap();
        book.row(&[Cell::Text("=SUM(A1)"), Cell::Number(12)]).unwrap();
        book.row(&[Cell::Text(&"y".repeat(CELL_CHARS + 5)), Cell::Empty])
            .unwrap();
        book.table("Summary", &[], &[]).unwrap();
        book.row(&[Cell::Text("records"), Cell::Number(2)]).unwrap();
        assert_eq!(book.truncated_cells, 1);
        book.save(&path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..2], b"PK", "an XLSX file is a ZIP archive");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("xl/worksheets/sheet2.xml"));
    }
}
