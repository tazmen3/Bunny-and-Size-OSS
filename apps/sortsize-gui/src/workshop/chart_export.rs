//! Export des graphiques en image (E07, ADR 0100) : Treemap et Répartition,
//! en SVG. Le dessin est refait à partir des données affichées, sans capture
//! d'écran ni bibliothèque d'images : un fichier vectoriel lisible par les
//! navigateurs, les suites bureautiques et les logiciels de dessin.
use super::*;

/// Mêmes teintes que `TilePalette` dans `main.slint`.
const TILE_PALETTE: [&str; 8] = [
    "#23658a", "#386b47", "#704e89", "#8a4b35", "#356b72", "#805d20", "#4f5c70", "#6e532b",
];

/// Texte ou attribut XML sûr : un nom de fichier peut contenir `<`, `&`…
pub(super) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
    out
}

fn header(width: u32, height: u32, title: &str, subtitle: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" \
         viewBox=\"0 0 {width} {height}\" font-family=\"sans-serif\">\n\
         <title>{t}</title>\n\
         <rect width=\"{width}\" height=\"{height}\" fill=\"#ffffff\"/>\n\
         <text x=\"16\" y=\"28\" font-size=\"16\" font-weight=\"600\" fill=\"#1f2328\">{t}</text>\n\
         <text x=\"16\" y=\"48\" font-size=\"12\" fill=\"#1f2328\">{s}</text>\n",
        t = escape(title),
        s = escape(subtitle),
    )
}

/// Largeur estimée d'un caractère, en fraction du corps, par excès pour une
/// police sans empattement en demi-gras : aucune mesure n'est disponible ici.
fn advance(c: char) -> f32 {
    match c {
        'i' | 'j' | 'l' | 'I' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' => 0.36,
        'f' | 'r' | 't' | ' ' | '(' | ')' | '[' | ']' | '-' | '/' => 0.46,
        'm' | 'w' | 'M' | 'W' | '@' | '%' | '…' | '▸' => 1.02,
        c if c.is_ascii_uppercase() => 0.8,
        c if (c as u32) < 0x1100 => 0.7,
        // Idéogrammes et émojis : un corps entier.
        _ => 1.1,
    }
}

/// Texte entier s'il tient, sinon abrégé avec « … ». `None` quand il ne
/// resterait pas trois caractères : une case muette vaut mieux.
fn fitted(text: &str, size: f32, room: f32) -> Option<String> {
    let width = |text: &str| text.chars().map(advance).sum::<f32>() * size;
    if width(text) <= room {
        return Some(text.into());
    }
    let mut kept = String::new();
    let mut used = advance('…') * size;
    for c in text.chars() {
        used += advance(c) * size;
        if used > room {
            break;
        }
        kept.push(c);
    }
    (kept.chars().count() >= 3).then(|| format!("{}…", kept.trim_end()))
}

/// Treemap affichée (mosaïque ou bandes), 1200 × 800 pixels.
pub(super) fn treemap(tiles: &[crate::MapTile], bands: bool, title: &str, subtitle: &str) -> String {
    let (left, top, width, height) = (16.0f32, 64.0f32, 1168.0f32, 720.0f32);
    let mut svg = header(1200, 800, title, subtitle);
    for (index, tile) in tiles.iter().enumerate() {
        let (x, y, w, h) = if bands {
            (tile.band_x, 0.0, tile.band_w, 1.0)
        } else {
            (tile.x, tile.y, tile.w, tile.h)
        };
        let (x, y, w, h) = (left + x * width, top + y * height, w * width, h * height);
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        let colour = TILE_PALETTE[tile.color_index.rem_euclid(8) as usize];
        svg.push_str(&format!(
            "<g><title>{}</title><clipPath id=\"t{index}\"><rect x=\"{x:.2}\" y=\"{y:.2}\" width=\"{w:.2}\" height=\"{h:.2}\"/></clipPath>\
             <rect x=\"{x:.2}\" y=\"{y:.2}\" width=\"{w:.2}\" height=\"{h:.2}\" fill=\"{colour}\" stroke=\"#ffffff\" stroke-width=\"1\"/>",
            escape(&format!("{} · {}", tile.name, tile.size)),
        ));
        if w >= 48.0 && h >= 34.0 {
            let marker = if tile.directory { "▸ " } else { "" };
            let name = fitted(&tile.name, 12.0, w - 12.0 - marker.chars().map(advance).sum::<f32>() * 12.0);
            // A size cut short would be a wrong number: whole or absent.
            let size = fitted(&tile.size, 11.0, w - 12.0).filter(|size| *size == tile.size.as_str());
            svg.push_str(&format!("<g clip-path=\"url(#t{index})\" fill=\"#ffffff\">"));
            if let Some(name) = name {
                svg.push_str(&format!(
                    "<text x=\"{:.2}\" y=\"{:.2}\" font-size=\"12\" font-weight=\"600\">{}</text>",
                    x + 6.0,
                    y + 16.0,
                    escape(&format!("{marker}{name}")),
                ));
            }
            if let Some(size) = size {
                svg.push_str(&format!(
                    "<text x=\"{:.2}\" y=\"{:.2}\" font-size=\"11\">{}</text>",
                    x + 6.0,
                    y + 31.0,
                    escape(&size),
                ));
            }
            svg.push_str("</g>");
        }
        svg.push_str("</g>\n");
    }
    svg.push_str("</svg>\n");
    svg
}

/// Répartition affichée : camembert et tableau à barres.
pub(super) fn distribution(
    rows: &[crate::DistributionRow],
    title: &str,
    subtitle: &str,
    headings: [&str; 4],
) -> String {
    let row_height = 26;
    let height = (96 + rows.len() as u32 * row_height).max(380);
    let mut svg = header(1000, height, title, subtitle);
    let hex = |c: slint::Color| format!("#{:02x}{:02x}{:02x}", c.red(), c.green(), c.blue());
    svg.push_str("<g transform=\"translate(16 72) scale(2.8)\">\n");
    for row in rows {
        if !row.slice.is_empty() {
            svg.push_str(&format!(
                "<path d=\"{}\" fill=\"{}\" stroke=\"#ffffff\" stroke-width=\"0.4\"/>\n",
                escape(&row.slice),
                hex(row.color)
            ));
        }
    }
    svg.push_str("</g>\n");
    let (label_x, bar_x, bar_w, share_x, size_x, files_x) = (320, 560, 180, 810, 900, 984);
    let [group, share, size, files] = headings.map(escape);
    svg.push_str(&format!(
        "<g font-size=\"11\" font-weight=\"600\" fill=\"#1f2328\">\
         <text x=\"{label_x}\" y=\"80\">{group}</text>\
         <text x=\"{share_x}\" y=\"80\" text-anchor=\"end\">{share}</text>\
         <text x=\"{size_x}\" y=\"80\" text-anchor=\"end\">{size}</text>\
         <text x=\"{files_x}\" y=\"80\" text-anchor=\"end\">{files}</text></g>\n"
    ));
    for (index, row) in rows.iter().enumerate() {
        let y = 100 + index as u32 * row_height;
        let colour = hex(row.color);
        let fill = (row.fraction.clamp(0.0, 1.0) * bar_w as f32).max(0.0);
        svg.push_str(&format!(
            "<g font-size=\"12\" fill=\"#1f2328\">\
             <rect x=\"{}\" y=\"{}\" width=\"12\" height=\"12\" rx=\"2\" fill=\"{colour}\"/>\
             <text x=\"{}\" y=\"{}\">{}</text>\
             <rect x=\"{bar_x}\" y=\"{}\" width=\"{bar_w}\" height=\"10\" rx=\"2\" fill=\"#eeeeee\"/>\
             <rect x=\"{bar_x}\" y=\"{}\" width=\"{fill:.2}\" height=\"10\" rx=\"2\" fill=\"{colour}\"/>\
             <text x=\"{share_x}\" y=\"{}\" text-anchor=\"end\">{}</text>\
             <text x=\"{size_x}\" y=\"{}\" text-anchor=\"end\">{}</text>\
             <text x=\"{files_x}\" y=\"{}\" text-anchor=\"end\">{}</text></g>\n",
            label_x - 18,
            y - 10,
            label_x,
            y,
            escape(&row.label),
            y - 9,
            y - 9,
            y,
            escape(&row.share),
            y,
            escape(&row.size),
            y,
            escape(&row.files),
        ));
    }
    svg.push_str("</svg>\n");
    svg
}

/// Écrit le fichier à côté puis le renomme, comme les exports de résultats.
fn write(path: &std::path::Path, svg: &str) -> std::io::Result<()> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut stage = tempfile::Builder::new()
        .prefix(".bunny-export-")
        .tempfile_in(parent)?;
    stage.write_all(svg.as_bytes())?;
    stage.as_file().sync_all()?;
    stage.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[derive(Default)]
pub(super) struct State {
    picker: Option<crate::folder_picker::FolderPicker<Result<PathBuf, String>>>,
}

impl Host {
    /// `chart` : 0 pour la Treemap, 1 pour la Répartition.
    pub(super) fn export_chart(&mut self, w: &SortSizeWindow, chart: i32) {
        if self.chart_export.picker.is_some() {
            return;
        }
        let (svg, name) = if chart == 1 {
            let rows: Vec<_> = w.get_distribution_rows().iter().collect();
            if rows.is_empty() {
                return;
            }
            let mode = [
                tr_in!("ui", "By type"),
                tr_in!("ui", "By extension"),
                tr_in!("ui", "By age"),
                tr_in!("ui", "By owner"),
            ][w.get_distribution_mode().clamp(0, 3) as usize];
            (
                distribution(
                    &rows,
                    &format!(
                        "{}{} · {mode}",
                        tr_in!("ui", "DISTRIBUTION · "),
                        w.get_distribution_scope()
                    ),
                    &w.get_distribution_summary(),
                    [
                        tr_in!("ui", "Group"),
                        tr_in!("ui", "Share"),
                        tr_in!("ui", "Size"),
                        tr_in!("ui", "Files"),
                    ],
                ),
                "Bunny-and-Size-repartition.svg",
            )
        } else {
            let tiles: Vec<_> = w.get_tiles().iter().collect();
            if tiles.is_empty() {
                return;
            }
            (
                treemap(
                    &tiles,
                    w.get_treemap_mode() == 1,
                    &format!("{} · {}", tr_in!("ui", "Treemap"), w.get_current_path()),
                    &w.get_current_folder_summary_text(),
                ),
                "Bunny-and-Size-treemap.svg",
            )
        };
        let dialog = rfd::FileDialog::new()
            .set_title(tr!("Export the chart"))
            .set_parent(&w.window().window_handle())
            .set_file_name(name)
            .add_filter(tr!("SVG image"), &["svg"]);
        let pick = move || {
            let path = dialog.save_file()?;
            Some(write(&path, &svg).map(|()| path).map_err(|e| e.to_string()))
        };
        if let Ok(picker) = crate::folder_picker::FolderPicker::start(pick) {
            self.chart_export.picker = Some(picker);
        }
    }

    pub(super) fn poll_chart_export(&mut self, w: &SortSizeWindow) {
        let Some(result) = self.chart_export.picker.as_ref().and_then(|p| p.poll()) else {
            return;
        };
        self.chart_export.picker = None;
        match result {
            Ok(Some(Ok(path))) => {
                w.set_status(tr_format!("Image saved: {}", label(&path)).into())
            }
            Ok(Some(Err(message))) => {
                w.set_status(tr_format!("Export failed: {}", message).into())
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(name: &str, x: f32, w: f32) -> crate::MapTile {
        crate::MapTile {
            name: name.into(),
            size: "1 MiB".into(),
            x,
            y: 0.0,
            w,
            h: 1.0,
            band_x: x,
            band_w: w,
            ..Default::default()
        }
    }

    #[test]
    fn treemap_svg_escapes_names_and_skips_labels_of_tiny_tiles() {
        let svg = treemap(
            &[tile("a<b>&c", 0.0, 0.9), tile("tiny", 0.9, 0.01)],
            false,
            "Treemap · /x",
            "",
        );
        assert!(svg.starts_with("<?xml"));
        assert!(svg.trim_end().ends_with("</svg>"));
        assert!(svg.contains("a&lt;b&gt;&amp;c"));
        assert!(!svg.contains(">tiny<"), "11 px wide: no label");
        assert_eq!(svg.matches("<clipPath").count(), 2);
    }

    #[test]
    fn treemap_svg_shortens_the_names_that_do_not_fit() {
        let long = "vacances-en-famille-2026.tar.gz";
        // 0.06 of the 1168 px of the map: 70 px.
        let svg = treemap(&[tile(long, 0.0, 0.94), tile(long, 0.94, 0.06)], false, "T", "");
        assert_eq!(svg.matches(&format!(">{long}</text>")).count(), 1);
        assert_eq!(svg.matches(&format!("<title>{long} · 1 MiB</title>")).count(), 2);
        let short = svg.split("</text>").find(|part| part.ends_with('…')).unwrap();
        let shown = short.rsplit('>').next().unwrap().trim_end_matches('…');
        assert!(long.starts_with(shown) && shown.len() >= 3, "{shown}");
        assert_eq!(fitted("abc", 12.0, 100.0).unwrap(), "abc");
        assert_eq!(fitted("abcdefgh", 12.0, 20.0), None);
        for room in 30..200 {
            if let Some(text) = fitted(long, 12.0, room as f32) {
                assert!(text.chars().map(advance).sum::<f32>() * 12.0 <= room as f32, "{text}");
            }
        }
    }

    #[test]
    fn distribution_svg_has_one_slice_and_one_row_per_group() {
        let row = |label: &str, slice: &str| crate::DistributionRow {
            label: label.into(),
            size: "1 MiB".into(),
            files: "3".into(),
            share: "50,0 %".into(),
            fraction: 0.5,
            color: slint::Color::from_rgb_u8(0x3b, 0x6e, 0x4f),
            slice: slice.into(),
        };
        let svg = distribution(
            &[row("Images", "M 50 50 L 50 2 Z"), row("\"q\"", "M 50 50 L 2 50 Z")],
            "Répartition",
            "3 fichiers",
            ["Groupe", "Part", "Taille", "Fichiers"],
        );
        assert_eq!(svg.matches("<path ").count(), 2);
        assert!(svg.contains("fill=\"#3b6e4f\""));
        assert!(svg.contains("&quot;q&quot;"));
    }

    #[test]
    fn write_publishes_only_the_finished_file() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("chart.svg");
        write(&path, "<svg/>").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "<svg/>");
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1);
    }
}
