//! Onglet « Répartition » (E01 à E04, ADR 0099) : barres et camembert de la
//! répartition du dossier consulté, par type, extension, ancienneté ou
//! propriétaire. Le calcul a lieu sur le fil de travail, avec la page ;
//! ici, seulement la mise en forme.
use super::service::{DistributionPage, DistributionState, Navigate, TopScope};
use super::*;
use sortsize_core::distribution::{Age, Category, Counts, Distribution, OwnerGap};

/// Teintes des groupes nommés (bilan 11 de la RC3). Vingt couleurs, autant
/// que de groupes nommés montrés au plus (`SHOWN_GROUPS`) : aucune n'est
/// réutilisée dans une même vue. Dix teintes moyennes réparties sur le cercle
/// chromatique OKLCH, rangées pour que deux parts voisines soient éloignées,
/// puis dix teintes claires intercalées. Toutes restent lisibles sur le fond
/// clair comme sur le fond sombre ; le camembert sépare les parts d'un trait.
const PALETTE: [(u8, u8, u8); 20] = [
    (0x2e, 0x7a, 0x50),
    (0x4b, 0x67, 0xa3),
    (0x99, 0x4f, 0x59),
    (0x62, 0x71, 0x27),
    (0x06, 0x73, 0x96),
    (0x8c, 0x51, 0x7f),
    (0x84, 0x63, 0x13),
    (0x00, 0x7a, 0x78),
    (0x72, 0x5b, 0x9a),
    (0x97, 0x55, 0x32),
    (0xdb, 0x92, 0xaf),
    (0xb7, 0xad, 0x64),
    (0x58, 0xbb, 0xcc),
    (0xc4, 0x98, 0xd2),
    (0xd4, 0x9f, 0x68),
    (0x64, 0xbf, 0xa6),
    (0xa1, 0xa4, 0xe6),
    (0xe0, 0x94, 0x87),
    (0x8d, 0xb9, 0x7e),
    (0x77, 0xb1, 0xe3),
];
/// Restes et lacunes : des tons neutres, distincts entre eux, pour que
/// « Autres types » et « Sans extension » (ou les lacunes de propriétaire) ne
/// se confondent pas. Le même reste garde le même ton d'une vue à l'autre.
const NEUTRALS: [(u8, u8, u8); 5] = [
    // Autres types, autres extensions, autres propriétaires.
    (0x8c, 0x8c, 0x8c),
    // Sans extension ; propriétaire inconnu.
    (0x4d, 0x60, 0x74),
    // Date inconnue ; propriétaire non collecté.
    (0xc4, 0xc4, 0xc4),
    // Date postérieure à l'analyse ; propriétaire non pris en charge.
    (0xb4, 0xa2, 0x89),
    // Propriétaire : accès refusé.
    (0x7f, 0x6d, 0x67),
];
const OTHER: usize = 0;
const NO_EXTENSION: usize = 1;

pub(super) fn clear(window: &SortSizeWindow) {
    window.set_distribution_rows(ModelRc::default());
    window.set_distribution_scope("".into());
    window.set_distribution_summary("".into());
    window.set_distribution_note("".into());
}

fn category_label(category: Category) -> String {
    match category {
        Category::Images => tr!("Images"),
        Category::Videos => tr!("Videos"),
        Category::Audio => tr!("Audio"),
        Category::Documents => tr!("Documents"),
        Category::Archives => tr!("Archives and disk images"),
        Category::Code => tr!("Source code and web"),
        Category::Applications => tr!("Applications and libraries"),
        Category::Data => tr!("Data, databases and logs"),
        Category::Other => tr!("Other types"),
        Category::NoExtension => tr!("No extension"),
    }
    .to_string()
}

fn age_label(age: Age) -> String {
    match age {
        Age::UnderOneMonth => tr!("Less than 1 month"),
        Age::OneToThreeMonths => tr!("1 to 3 months"),
        Age::ThreeToSixMonths => tr!("3 to 6 months"),
        Age::SixToTwelveMonths => tr!("6 to 12 months"),
        Age::OneToTwoYears => tr!("1 to 2 years"),
        Age::TwoToFiveYears => tr!("2 to 5 years"),
        Age::FiveYearsOrMore => tr!("5 years or more"),
        Age::Future => tr!("Dated after the scan"),
        Age::Unknown => tr!("Unknown date"),
    }
    .to_string()
}

fn gap_label(gap: OwnerGap) -> String {
    match gap {
        OwnerGap::NotCollected => tr!("Owner not collected"),
        OwnerGap::Unsupported => tr!("Owner not supported"),
        OwnerGap::AccessDenied => tr!("Owner: access denied"),
        OwnerGap::Unknown => tr!("Unknown owner"),
    }
    .to_string()
}

/// Un groupe à afficher : libellé, comptes, ton neutre pour les restes.
struct Item {
    label: String,
    counts: Counts,
    /// Index dans `NEUTRALS` pour un reste ou une lacune, sinon teinte de la palette.
    neutral: Option<usize>,
}

fn items(d: &Distribution, mode: i32, owner_names: &[String]) -> Vec<Item> {
    let item = |label: String, counts: Counts, neutral: Option<usize>| Item {
        label,
        counts,
        neutral,
    };
    let mut out = Vec::new();
    match mode {
        1 => {
            for g in &d.extensions {
                out.push(item(format!(".{}", g.key), g.counts, None));
            }
            out.push(item(
                tr!("Other extensions").to_string(),
                d.other_extensions,
                Some(OTHER),
            ));
            if let Some(g) = d
                .categories
                .iter()
                .find(|g| g.key == Category::NoExtension)
            {
                out.push(item(category_label(g.key), g.counts, Some(NO_EXTENSION)));
            }
        }
        2 => {
            for g in &d.ages {
                let neutral = match g.key {
                    Age::Unknown => Some(2),
                    Age::Future => Some(3),
                    _ => None,
                };
                out.push(item(age_label(g.key), g.counts, neutral));
            }
        }
        3 => {
            for (i, g) in d.owners.iter().enumerate() {
                let name = owner_names.get(i).cloned().unwrap_or_else(|| {
                    crate::owner_view::fallback(sortsize_core::MetadataValue::Known {
                        value: g.key,
                        accuracy: sortsize_core::ValueAccuracy::Exact,
                    })
                    .to_string()
                });
                out.push(item(name, g.counts, None));
            }
            out.push(item(
                tr!("Other owners").to_string(),
                d.other_owners,
                Some(OTHER),
            ));
            for g in &d.owner_gaps {
                let neutral = match g.key {
                    OwnerGap::Unknown => NO_EXTENSION,
                    OwnerGap::NotCollected => 2,
                    OwnerGap::Unsupported => 3,
                    OwnerGap::AccessDenied => 4,
                };
                out.push(item(gap_label(g.key), g.counts, Some(neutral)));
            }
        }
        _ => {
            for g in &d.categories {
                let neutral = match g.key {
                    Category::Other => Some(OTHER),
                    Category::NoExtension => Some(NO_EXTENSION),
                    _ => None,
                };
                out.push(item(category_label(g.key), g.counts, neutral));
            }
        }
    }
    out.retain(|i| i.counts.files > 0);
    out
}

/// Couleur de chaque groupe, dans l'ordre affiché : les groupes nommés
/// prennent les teintes de la palette dans l'ordre, les restes leur ton neutre.
/// Camembert, pastilles, barres et export SVG lisent tous cette couleur.
fn colours(list: &[Item]) -> Vec<(u8, u8, u8)> {
    let mut named = 0;
    list.iter()
        .map(|item| match item.neutral {
            Some(index) => NEUTRALS[index % NEUTRALS.len()],
            None => {
                named += 1;
                PALETTE[(named - 1) % PALETTE.len()]
            }
        })
        .collect()
}

fn point(turn: f64) -> (f64, f64) {
    let angle = turn * std::f64::consts::TAU - std::f64::consts::FRAC_PI_2;
    (50. + 48. * angle.cos(), 50. + 48. * angle.sin())
}

/// Part de camembert en commandes SVG, dans une boîte de 100 × 100.
fn slice(start: f64, end: f64) -> String {
    if end - start <= 0. {
        return String::new();
    }
    if end - start >= 0.9999 {
        // Un arc ne peut pas joindre un point à lui-même : deux demi-disques.
        return "M 50 2 A 48 48 0 1 1 50 98 A 48 48 0 1 1 50 2 Z".into();
    }
    let (x0, y0) = point(start);
    let (x1, y1) = point(end);
    let large = if end - start > 0.5 { 1 } else { 0 };
    format!("M 50 50 L {x0:.3} {y0:.3} A 48 48 0 {large} 1 {x1:.3} {y1:.3} Z")
}

fn share(part: u128, total: u128) -> String {
    if total == 0 {
        return "—".into();
    }
    let permille = part.saturating_mul(1000) / total;
    format!("{} %", crate::number_format::tenths(permille))
}

/// `owner_labels`: account names of the listed owners, when they are shown.
pub(super) fn render(
    window: &SortSizeWindow,
    page: Option<&DistributionPage>,
    units: crate::units::Units,
    owner_labels: Option<&[String]>,
) {
    let Some(page) = page else {
        clear(window);
        return;
    };
    window.set_distribution_scope(label(&page.scope).into());
    let d = match &page.state {
        DistributionState::Ready(d) => d,
        DistributionState::AfterScan => {
            window.set_distribution_rows(ModelRc::default());
            window.set_distribution_summary("".into());
            window.set_distribution_note(
                tr!("The distribution is calculated when the scan finishes.").into(),
            );
            return;
        }
        DistributionState::Unavailable(error) => {
            window.set_distribution_rows(ModelRc::default());
            window.set_distribution_summary("".into());
            window.set_distribution_note(
                format!("{}\n{error}", tr!("The distribution could not be calculated.")).into(),
            );
            return;
        }
    };
    let mode = window.get_distribution_mode();
    let list = items(d, mode, owner_labels.unwrap_or(&page.owner_names));
    let total = d.totals.known_bytes;
    let mut turn = 0.;
    let colours = colours(&list);
    let rows: Vec<crate::DistributionRow> = list
        .iter()
        .zip(colours)
        .map(|(i, (r, g, b))| {
            let fraction = if total == 0 {
                0.
            } else {
                i.counts.known_bytes as f64 / total as f64
            };
            let path = slice(turn, turn + fraction);
            turn += fraction;
            crate::DistributionRow {
                label: i.label.clone().into(),
                size: units
                    .format(u64::try_from(i.counts.known_bytes).unwrap_or(u64::MAX))
                    .into(),
                files: crate::number_format::integer(u128::from(i.counts.files)).into(),
                share: share(i.counts.known_bytes, total).into(),
                fraction: fraction as f32,
                color: slint::Color::from_rgb_u8(r, g, b),
                slice: path.into(),
            }
        })
        .collect();
    window.set_distribution_rows(Rc::new(VecModel::from(rows)).into());
    window.set_distribution_summary(
        tr_format!(
            "{} files · {} known",
            crate::number_format::integer(u128::from(d.totals.files)),
            units.format(u64::try_from(total).unwrap_or(u64::MAX))
        )
        .into(),
    );
    let mut notes = Vec::new();
    if d.totals.unknown_sizes > 0 {
        notes.push(tr_format!(
            "{} files of unknown size are counted but not included in the percentages.",
            crate::number_format::integer(u128::from(d.totals.unknown_sizes))
        ));
    }
    if mode == 2 {
        notes.push(
            tr!("Age of the last modification, counted from the scan date; months are 30 days, years 365 days.")
                .to_string(),
        );
    }
    if mode == 3
        && d.owner_gaps
            .iter()
            .any(|g| g.key == OwnerGap::NotCollected && g.counts.files == d.totals.files)
        && d.totals.files > 0
    {
        notes.push(
            tr!("Owners were not collected. Enable \"Collect owners\" before the next scan.")
                .to_string(),
        );
    }
    window.set_distribution_note(notes.join("\n").into());
}

/// Identifiants natifs des propriétaires montrés, sur le fil de travail :
/// le texte de secours. Les noms de compte viennent du coordinateur des
/// propriétaires (`owners.rs`) quand « Afficher les noms de compte » est cochée.
pub(super) fn owner_names(d: &Distribution) -> Vec<String> {
    d.owners
        .iter()
        .map(|g| sortsize_owner_resolution::owner_id_text(g.key).unwrap_or_default())
        .collect()
}

impl Host {
    fn current_folder_scope(&self) -> Option<TopScope> {
        let page = self.current.as_ref()?;
        let context = page.frame.stamp.context;
        Some(TopScope {
            key: EntryKey {
                inventory: context.inventory,
                generation: context.generation,
                entry: page.parent_entry,
            },
            path: Arc::new(PathBuf::from(&page.path)),
        })
    }

    pub(super) fn show_distribution(&mut self, window: &SortSizeWindow) {
        let Some(scope) = self.current_folder_scope() else {
            window.set_distribution_visible(false);
            return;
        };
        let key = scope.key;
        window.set_distribution_scope(label(&scope.path).into());
        if self.try_navigate(Navigate::Distribution(Some(scope))) {
            self.distribution_requested = Some(key);
            window.set_distribution_rows(ModelRc::default());
            window.set_distribution_summary("".into());
            window.set_distribution_note(tr!("Preparing inventory…").into());
            window.set_distribution_visible(true);
        }
    }

    pub(super) fn close_distribution(&mut self, window: &SortSizeWindow) {
        window.set_distribution_visible(false);
        self.distribution_requested = None;
        clear(window);
        self.try_navigate(Navigate::Distribution(None));
    }

    pub(super) fn render_distribution(&self, window: &SortSizeWindow) {
        if let Some(page) = self.current.as_ref() {
            let labels = page.distribution.as_ref().and_then(|distribution| {
                let DistributionState::Ready(d) = &distribution.state else {
                    return None;
                };
                let ids: Vec<_> = d.owners.iter().map(|g| g.key).collect();
                self.distribution_owners
                    .labels(&ids, &distribution.owner_names)
                    .filter(|_| window.get_resolve_owner())
            });
            render(window, page.distribution.as_ref(), page.units, labels.as_deref());
        }
    }

    /// VIEW-008 : la répartition suit le dossier consulté dans l'arbre et
    /// la liste. Appelé après chaque page appliquée.
    pub(super) fn follow_distribution(&mut self, window: &SortSizeWindow) {
        if !window.get_distribution_visible() {
            return;
        }
        let Some(scope) = self.current_folder_scope() else {
            return;
        };
        let shown = self
            .current
            .as_ref()
            .and_then(|page| page.distribution.as_ref())
            .map(|d| d.key);
        if shown == Some(scope.key) {
            self.distribution_requested = None;
            self.render_distribution(window);
        } else if self.distribution_requested != Some(scope.key) {
            self.show_distribution(window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sortsize_core::distribution::Accumulator;
    use std::{ffi::OsStr, time::SystemTime};

    #[test]
    fn slices_cover_the_disc_and_a_single_group_is_a_full_circle() {
        assert_eq!(slice(0., 0.), "");
        assert!(slice(0., 1.).starts_with("M 50 2 A"));
        let quarter = slice(0., 0.25);
        assert!(quarter.starts_with("M 50 50 L 50.000 2.000 A 48 48 0 0 1 98.000 50.000"));
        assert!(slice(0., 0.75).contains(" 0 1 1 "), "large arc flag");
    }

    #[test]
    fn groups_hide_empty_rows_and_keep_gaps_last_in_grey() {
        let mut a = Accumulator::new(SystemTime::UNIX_EPOCH);
        a.add_file(
            OsStr::new("a.jpg"),
            Some(30),
            None,
            &sortsize_core::MetadataValue::NotCollected,
        );
        a.add_file(
            OsStr::new("b"),
            None,
            None,
            &sortsize_core::MetadataValue::NotCollected,
        );
        let d = a.finish();
        let types = items(&d, 0, &[]);
        assert_eq!(types.len(), 2, "only non-empty categories");
        assert!(types[0].neutral.is_none());
        assert_eq!(types[1].neutral, Some(NO_EXTENSION));
        let owners = items(&d, 3, &[]);
        assert_eq!(owners.len(), 1);
        assert!(owners[0].neutral.is_some());
        assert_eq!(owners[0].counts.files, 2);
        assert_eq!(share(1, 3), format!("{} %", crate::number_format::tenths(333)));
        assert_eq!(share(1, 0), "—");
    }

    /// Bilan 11 de la RC3 : « Autres types » et « Sans extension » avaient le
    /// même gris, et la palette se répétait au onzième groupe nommé.
    #[test]
    fn every_visible_group_has_its_own_colour_in_every_view() {
        let mut a = Accumulator::new(SystemTime::UNIX_EPOCH);
        let collected = sortsize_core::MetadataValue::NotCollected;
        // Plus d'extensions que de groupes montrés, pour remplir chaque vue.
        for index in 0..40u64 {
            a.add_file(
                OsStr::new(&format!("f{index}.e{index}")),
                Some(1000 + index),
                None,
                &collected,
            );
        }
        for name in ["a.jpg", "b.mp4", "c.mp3", "d.pdf", "e.zip", "f.rs", "g.exe", "h.db"] {
            a.add_file(OsStr::new(name), Some(10), None, &collected);
        }
        a.add_file(OsStr::new("README"), Some(5000), None, &collected);
        let d = a.finish();
        for mode in 0..4 {
            let list = items(&d, mode, &[]);
            let colours = colours(&list);
            assert_eq!(colours.len(), list.len());
            let distinct: std::collections::HashSet<_> = colours.iter().collect();
            assert_eq!(distinct.len(), colours.len(), "view {mode} repeats a colour");
        }
        // Residuals are identified by their tone index, whatever the language.
        let colour_of = |list: &[Item], neutral: usize| {
            let index = list
                .iter()
                .position(|i| i.neutral == Some(neutral))
                .unwrap();
            colours(list)[index]
        };
        let types = items(&d, 0, &[]);
        assert_ne!(colour_of(&types, OTHER), colour_of(&types, NO_EXTENSION));
        let extensions = items(&d, 1, &[]);
        assert_eq!(
            extensions.iter().filter(|i| i.neutral.is_none()).count(),
            sortsize_core::distribution::SHOWN_GROUPS
        );
        assert_ne!(
            colour_of(&extensions, OTHER),
            colour_of(&extensions, NO_EXTENSION)
        );
        // A residual keeps the same tone from one view to the other.
        assert_eq!(
            colour_of(&types, NO_EXTENSION),
            colour_of(&extensions, NO_EXTENSION)
        );
        assert_eq!(colour_of(&types, OTHER), colour_of(&extensions, OTHER));
        // Neutral tones never reuse a palette colour.
        assert!(NEUTRALS.iter().all(|tone| !PALETTE.contains(tone)));
        assert!(PALETTE.len() >= sortsize_core::distribution::SHOWN_GROUPS);
    }
}
