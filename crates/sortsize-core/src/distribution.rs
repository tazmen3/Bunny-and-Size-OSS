//! Répartition d'un périmètre par type, extension, ancienneté et propriétaire
//! (E01 à E03, ADR 0099). Accumulateur pur : chaque source de données
//! (arbre direct, inventaire SQLite) lui passe ses fichiers un à un.
//!
//! Base : fichiers réguliers, taille logique. Une taille, une date ou un
//! propriétaire inconnus sont comptés à part, jamais comme zéro (META-006).
//! La mémoire est bornée : au plus [`MAX_EXTENSION_KEYS`] extensions et
//! [`MAX_OWNER_KEYS`] propriétaires distincts sont suivis ; au-delà, les
//! fichiers vont dans « autres », comptés exactement.
use crate::{MetadataValue, NativeOwnerId};
use std::{
    collections::HashMap,
    ffi::OsStr,
    time::{Duration, SystemTime},
};

/// Extensions distinctes suivies pendant l'accumulation.
pub const MAX_EXTENSION_KEYS: usize = 256;
/// Propriétaires distincts suivis pendant l'accumulation.
pub const MAX_OWNER_KEYS: usize = 64;
/// Groupes conservés dans le résultat, le reste étant fusionné dans « autres ».
pub const SHOWN_GROUPS: usize = 20;
/// Une extension plus longue n'en est vraisemblablement pas une.
const MAX_EXTENSION_BYTES: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub files: u64,
    pub known_bytes: u128,
    pub unknown_sizes: u64,
}
impl Counts {
    fn add(&mut self, logical: Option<u64>) {
        self.files += 1;
        match logical {
            Some(bytes) => self.known_bytes += u128::from(bytes),
            None => self.unknown_sizes += 1,
        }
    }
    fn merge(&mut self, other: Counts) {
        self.files += other.files;
        self.known_bytes += other.known_bytes;
        self.unknown_sizes += other.unknown_sizes;
    }
}

/// Catégories portables, déduites de l'extension seule (aucune lecture de
/// contenu, aucune association propre au système). Ordre d'affichage fixe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Images,
    Videos,
    Audio,
    Documents,
    Archives,
    Code,
    Applications,
    Data,
    Other,
    NoExtension,
}
impl Category {
    pub const ALL: [Category; 10] = [
        Category::Images,
        Category::Videos,
        Category::Audio,
        Category::Documents,
        Category::Archives,
        Category::Code,
        Category::Applications,
        Category::Data,
        Category::Other,
        Category::NoExtension,
    ];
    fn index(self) -> usize {
        Self::ALL.iter().position(|c| *c == self).unwrap()
    }
}

/// Catégorie d'une extension (sans le point), insensible à la casse ASCII.
pub fn category(extension: &OsStr) -> Category {
    if extension.is_empty() {
        return Category::NoExtension;
    }
    let Some(text) = extension.to_str() else {
        return Category::Other;
    };
    let lower = text.to_ascii_lowercase();
    match lower.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "tif" | "tiff" | "webp" | "heic" | "heif"
        | "avif" | "svg" | "ico" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "orf"
        | "rw2" | "psd" | "xcf" | "jxl" => Category::Images,
        "mp4" | "mkv" | "mov" | "avi" | "wmv" | "webm" | "m4v" | "mpg" | "mpeg" | "ts" | "m2ts"
        | "mts" | "3gp" | "flv" | "vob" | "ogv" => Category::Videos,
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "oga" | "opus" | "m4a" | "wma" | "aiff"
        | "aif" | "alac" | "mid" | "midi" => Category::Audio,
        "pdf" | "doc" | "docx" | "odt" | "rtf" | "txt" | "md" | "xls" | "xlsx" | "ods" | "csv"
        | "ppt" | "pptx" | "odp" | "epub" | "tex" | "pages" | "numbers" | "key" => {
            Category::Documents
        }
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "lz" | "lz4"
        | "cab" | "iso" | "img" | "dmg" | "vhd" | "vhdx" | "vmdk" | "qcow2" => Category::Archives,
        "rs" | "c" | "h" | "cpp" | "hpp" | "cc" | "cs" | "java" | "kt" | "py" | "js" | "mjs"
        | "tsx" | "jsx" | "go" | "rb" | "php" | "swift" | "sh" | "ps1" | "bat" | "cmd" | "html"
        | "htm" | "css" | "scss" | "toml" | "yaml" | "yml" | "xml" | "json" | "slint" | "lua"
        | "pl" | "r" | "sql" => Category::Code,
        "exe" | "dll" | "msi" | "sys" | "so" | "dylib" | "apk" | "aab" | "appimage" | "deb"
        | "rpm" | "flatpak" | "snap" | "jar" | "app" | "bin" | "o" | "a" | "lib" | "rlib"
        | "pdb" => Category::Applications,
        "db" | "sqlite" | "sqlite3" | "mdb" | "accdb" | "pst" | "ost" | "bak" | "log" | "dat"
        | "parquet" | "npy" | "h5" | "safetensors" | "gguf" | "ckpt" | "pt" | "onnx" => {
            Category::Data
        }
        _ => Category::Other,
    }
}

/// Ancienneté de la dernière modification, comptée depuis la date de mesure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Age {
    UnderOneMonth,
    OneToThreeMonths,
    ThreeToSixMonths,
    SixToTwelveMonths,
    OneToTwoYears,
    TwoToFiveYears,
    FiveYearsOrMore,
    /// Date postérieure à la mesure (horloge ou fichier en avance).
    Future,
    Unknown,
}
impl Age {
    pub const ALL: [Age; 9] = [
        Age::UnderOneMonth,
        Age::OneToThreeMonths,
        Age::ThreeToSixMonths,
        Age::SixToTwelveMonths,
        Age::OneToTwoYears,
        Age::TwoToFiveYears,
        Age::FiveYearsOrMore,
        Age::Future,
        Age::Unknown,
    ];
    fn index(self) -> usize {
        Self::ALL.iter().position(|a| *a == self).unwrap()
    }
}

const DAY: u64 = 86_400;

/// Tranche d'ancienneté. Les mois valent 30 jours et les années 365 jours :
/// des limites stables et documentées plutôt qu'un calendrier local.
pub fn age(modified: Option<SystemTime>, reference: SystemTime) -> Age {
    let Some(modified) = modified else {
        return Age::Unknown;
    };
    let Ok(elapsed) = reference.duration_since(modified) else {
        return Age::Future;
    };
    let limits = [
        (30 * DAY, Age::UnderOneMonth),
        (90 * DAY, Age::OneToThreeMonths),
        (180 * DAY, Age::ThreeToSixMonths),
        (365 * DAY, Age::SixToTwelveMonths),
        (2 * 365 * DAY, Age::OneToTwoYears),
        (5 * 365 * DAY, Age::TwoToFiveYears),
    ];
    limits
        .into_iter()
        .find(|(limit, _)| elapsed < Duration::from_secs(*limit))
        .map_or(Age::FiveYearsOrMore, |(_, age)| age)
}

/// Date native enregistrée (secondes et nanosecondes depuis l'époque Unix,
/// éventuellement négatives) vers `SystemTime`. `None` si non représentable.
pub fn instant(seconds: i64, nanos: u32) -> Option<SystemTime> {
    if seconds >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(Duration::new(seconds as u64, nanos))
    } else {
        SystemTime::UNIX_EPOCH
            .checked_sub(Duration::from_secs(seconds.unsigned_abs()))
            .and_then(|t| t.checked_add(Duration::from_nanos(u64::from(nanos))))
    }
}

/// Absence de propriétaire, par raison (META-006).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerGap {
    NotCollected,
    Unsupported,
    AccessDenied,
    Unknown,
}
impl OwnerGap {
    pub const ALL: [OwnerGap; 4] = [
        OwnerGap::NotCollected,
        OwnerGap::Unsupported,
        OwnerGap::AccessDenied,
        OwnerGap::Unknown,
    ];
    fn index(self) -> usize {
        Self::ALL.iter().position(|g| *g == self).unwrap()
    }
}

/// Une ligne de résultat : clé et comptes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group<K> {
    pub key: K,
    pub counts: Counts,
}

/// Résultat figé, trié par octets connus décroissants pour les extensions
/// et les propriétaires ; ordre fixe pour les catégories et les âges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Distribution {
    pub totals: Counts,
    pub categories: Vec<Group<Category>>,
    pub ages: Vec<Group<Age>>,
    /// Extensions en minuscules ASCII, sans le point ; vide exclu
    /// (voir [`Category::NoExtension`]).
    pub extensions: Vec<Group<String>>,
    /// Extensions non montrées, non suivies ou non représentables.
    pub other_extensions: Counts,
    pub owners: Vec<Group<NativeOwnerId>>,
    pub other_owners: Counts,
    pub owner_gaps: Vec<Group<OwnerGap>>,
}

/// Accumulateur. `reference` est la date de mesure de l'inventaire.
pub struct Accumulator {
    reference: SystemTime,
    totals: Counts,
    categories: [Counts; 10],
    ages: [Counts; 9],
    extensions: HashMap<String, Counts>,
    other_extensions: Counts,
    owners: Vec<(NativeOwnerId, Counts)>,
    other_owners: Counts,
    owner_gaps: [Counts; 4],
}
impl Accumulator {
    pub fn new(reference: SystemTime) -> Self {
        Self {
            reference,
            totals: Counts::default(),
            categories: [Counts::default(); 10],
            ages: [Counts::default(); 9],
            extensions: HashMap::with_capacity(64),
            other_extensions: Counts::default(),
            owners: Vec::with_capacity(8),
            other_owners: Counts::default(),
            owner_gaps: [Counts::default(); 4],
        }
    }

    /// Ajoute un fichier régulier. `name` est son nom natif.
    pub fn add_file(
        &mut self,
        name: &OsStr,
        logical: Option<u64>,
        modified: Option<SystemTime>,
        owner: &MetadataValue<NativeOwnerId>,
    ) {
        self.totals.add(logical);
        let extension = std::path::Path::new(name).extension().unwrap_or_default();
        self.categories[category(extension).index()].add(logical);
        self.ages[age(modified, self.reference).index()].add(logical);
        if !extension.is_empty() {
            let key = extension
                .to_str()
                .filter(|text| text.len() <= MAX_EXTENSION_BYTES)
                .map(str::to_ascii_lowercase);
            match key {
                Some(key) if self.extensions.contains_key(&key) => {
                    self.extensions.get_mut(&key).unwrap().add(logical)
                }
                Some(key) if self.extensions.len() < MAX_EXTENSION_KEYS => {
                    self.extensions.entry(key).or_default().add(logical)
                }
                _ => self.other_extensions.add(logical),
            }
        }
        match owner {
            MetadataValue::Known { value, .. } => {
                if let Some((_, counts)) = self.owners.iter_mut().find(|(id, _)| id == value) {
                    counts.add(logical);
                } else if self.owners.len() < MAX_OWNER_KEYS {
                    let mut counts = Counts::default();
                    counts.add(logical);
                    self.owners.push((*value, counts));
                } else {
                    self.other_owners.add(logical);
                }
            }
            MetadataValue::NotCollected => {
                self.owner_gaps[OwnerGap::NotCollected.index()].add(logical)
            }
            MetadataValue::Unsupported => {
                self.owner_gaps[OwnerGap::Unsupported.index()].add(logical)
            }
            MetadataValue::AccessDenied => {
                self.owner_gaps[OwnerGap::AccessDenied.index()].add(logical)
            }
            MetadataValue::Unknown => self.owner_gaps[OwnerGap::Unknown.index()].add(logical),
        }
    }

    pub fn finish(self) -> Distribution {
        let by_bytes = |a: &Counts, b: &Counts| {
            b.known_bytes
                .cmp(&a.known_bytes)
                .then(b.files.cmp(&a.files))
        };
        let mut extensions: Vec<_> = self
            .extensions
            .into_iter()
            .map(|(key, counts)| Group { key, counts })
            .collect();
        extensions.sort_by(|a, b| by_bytes(&a.counts, &b.counts).then(a.key.cmp(&b.key)));
        let mut other_extensions = self.other_extensions;
        for group in extensions.drain(SHOWN_GROUPS.min(extensions.len())..) {
            other_extensions.merge(group.counts);
        }
        let mut owners: Vec<_> = self
            .owners
            .into_iter()
            .map(|(key, counts)| Group { key, counts })
            .collect();
        owners.sort_by(|a, b| by_bytes(&a.counts, &b.counts));
        let mut other_owners = self.other_owners;
        for group in owners.drain(SHOWN_GROUPS.min(owners.len())..) {
            other_owners.merge(group.counts);
        }
        Distribution {
            totals: self.totals,
            categories: Category::ALL
                .iter()
                .zip(self.categories)
                .map(|(key, counts)| Group { key: *key, counts })
                .collect(),
            ages: Age::ALL
                .iter()
                .zip(self.ages)
                .map(|(key, counts)| Group { key: *key, counts })
                .collect(),
            extensions,
            other_extensions,
            owners,
            other_owners,
            owner_gaps: OwnerGap::ALL
                .iter()
                .zip(self.owner_gaps)
                .map(|(key, counts)| Group { key: *key, counts })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ValueAccuracy;

    fn known(uid: u32) -> MetadataValue<NativeOwnerId> {
        MetadataValue::Known {
            value: NativeOwnerId::UnixUid(uid),
            accuracy: ValueAccuracy::Exact,
        }
    }

    #[test]
    fn categories_are_case_insensitive_and_name_empty_extensions() {
        assert_eq!(category(OsStr::new("JPG")), Category::Images);
        assert_eq!(category(OsStr::new("mkv")), Category::Videos);
        assert_eq!(category(OsStr::new("Pdf")), Category::Documents);
        assert_eq!(category(OsStr::new("zst")), Category::Archives);
        assert_eq!(category(OsStr::new("xyz")), Category::Other);
        assert_eq!(category(OsStr::new("")), Category::NoExtension);
    }

    #[test]
    fn ages_use_documented_limits_and_keep_gaps() {
        let reference = SystemTime::UNIX_EPOCH + Duration::from_secs(100 * 365 * DAY);
        let ago = |days: u64| Some(reference - Duration::from_secs(days * DAY));
        assert_eq!(age(ago(0), reference), Age::UnderOneMonth);
        assert_eq!(age(ago(29), reference), Age::UnderOneMonth);
        assert_eq!(age(ago(30), reference), Age::OneToThreeMonths);
        assert_eq!(age(ago(200), reference), Age::SixToTwelveMonths);
        assert_eq!(age(ago(365), reference), Age::OneToTwoYears);
        assert_eq!(age(ago(5 * 365), reference), Age::FiveYearsOrMore);
        assert_eq!(
            age(Some(reference + Duration::from_secs(1)), reference),
            Age::Future
        );
        assert_eq!(age(None, reference), Age::Unknown);
    }

    #[test]
    fn accumulator_counts_unknowns_apart_and_bounds_groups() {
        let reference = SystemTime::UNIX_EPOCH + Duration::from_secs(10 * 365 * DAY);
        let mut a = Accumulator::new(reference);
        a.add_file(OsStr::new("a.JPG"), Some(10), Some(reference), &known(1));
        a.add_file(OsStr::new("b.jpg"), None, None, &known(1));
        a.add_file(
            OsStr::new("README"),
            Some(5),
            Some(reference),
            &MetadataValue::NotCollected,
        );
        for i in 0..30 {
            a.add_file(
                OsStr::new(&format!("f.e{i}")),
                Some(1),
                Some(reference),
                &known(1000 + i),
            );
        }
        let d = a.finish();
        assert_eq!(d.totals.files, 33);
        assert_eq!(d.totals.known_bytes, 45);
        assert_eq!(d.totals.unknown_sizes, 1);
        let images = &d.categories[0];
        assert_eq!(images.key, Category::Images);
        assert_eq!(
            images.counts,
            Counts {
                files: 2,
                known_bytes: 10,
                unknown_sizes: 1
            }
        );
        assert_eq!(d.categories[9].counts.files, 1, "README has no extension");
        assert_eq!(d.ages[8].counts.files, 1, "unknown date stays a gap");
        assert_eq!(d.extensions[0].key, "jpg");
        assert_eq!(d.extensions.len(), SHOWN_GROUPS);
        let shown: u64 = d.extensions.iter().map(|g| g.counts.files).sum();
        assert_eq!(shown + d.other_extensions.files + 1, 33);
        assert_eq!(d.owners[0].key, NativeOwnerId::UnixUid(1));
        assert_eq!(d.owners.len(), SHOWN_GROUPS);
        let owned: u64 = d.owners.iter().map(|g| g.counts.files).sum();
        assert_eq!(owned + d.other_owners.files, 32);
        assert_eq!(d.owner_gaps[0].counts.files, 1);
    }

    #[test]
    fn owner_and_extension_keys_stay_bounded() {
        let reference = SystemTime::UNIX_EPOCH;
        let mut a = Accumulator::new(reference);
        for i in 0..(MAX_EXTENSION_KEYS as u32 + 10) {
            a.add_file(OsStr::new(&format!("f.x{i}")), Some(1), None, &known(i));
        }
        assert_eq!(a.extensions.len(), MAX_EXTENSION_KEYS);
        assert_eq!(a.owners.len(), MAX_OWNER_KEYS);
        let d = a.finish();
        let total =
            d.extensions.iter().map(|g| g.counts.files).sum::<u64>() + d.other_extensions.files;
        assert_eq!(total, MAX_EXTENSION_KEYS as u64 + 10);
    }
}
