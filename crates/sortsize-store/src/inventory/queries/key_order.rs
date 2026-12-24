//! Exact global order of a finished query on a recorded property other than
//! the logical size (E08, RC4 search table): name, reverse path, allocated
//! size, dates, owner and type. Keys are collected in memory under the
//! resource governor, sorted, then published as an immutable identity
//! sequence paged like the size order. No source FS I/O.
use super::sequence::{Sequence, Writer};
use super::*;
use crate::inventory::ordered::OwnerLabel;
use sortsize_core::{
    MetadataValue,
    resources::{Category, Governor, Reservation},
};

/// Property a [`KeyOrder`] ranks the matches by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderKey {
    /// Complete recorded path: the natural order, reversed when descending.
    Path,
    /// Final name, case aside, then its native bytes.
    Name,
    Allocated,
    Modified,
    Created,
    Accessed,
    /// Display label when one is given, otherwise the native identity.
    Owner,
    /// Entry kind, then lower-case extension.
    Kind,
}

/// Memory charged in steps while keys are collected.
const STEP: u64 = 1024 * 1024;

struct Record {
    missing: bool,
    value: Vec<u8>,
    position: u64,
    id: u64,
}

pub struct KeyOrder<'q, 's> {
    query: &'q Query<'s>,
    result: Sequence<8>,
}

fn time_key(value: Option<(i64, u32)>) -> (bool, Vec<u8>) {
    match value {
        Some((s, ns)) => {
            let mut bytes = ((s as u64) ^ (1 << 63)).to_be_bytes().to_vec();
            bytes.extend(ns.to_be_bytes());
            (false, bytes)
        }
        None => (true, Vec::new()),
    }
}

fn instant(value: MetadataValue<std::time::SystemTime>) -> Option<(i64, u32)> {
    match value {
        MetadataValue::Known { value, .. } => super::super::properties::instant(value),
        _ => None,
    }
}

impl<'s> Query<'s> {
    /// Ranks every match of a finished query by `key`. Unknown values come
    /// last in both directions; equal values keep the natural path order.
    /// Fails, leaving the query usable, when cancelled or when the keys do
    /// not fit the memory budget.
    pub fn order_by_key<'q>(
        &'q self,
        key: OrderKey,
        descending: bool,
        owner_labels: &[OwnerLabel],
        cancel: &CancellationToken,
    ) -> Result<KeyOrder<'q, 's>> {
        if !self.finished || self.counts.cancelled {
            return Err(Error::Contract("key order requires a finished query"));
        }
        let db = &self._store.db;
        let table = |name: &str| -> Result<bool> {
            Ok(db.query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?1",
                [name],
                |r| r.get::<_, i64>(0),
            )? > 0)
        };
        let sql = match key {
            OrderKey::Allocated => {
                Some("SELECT allocated FROM entries WHERE generation=?1 AND id=?2")
            }
            OrderKey::Modified => {
                Some("SELECT modified_s,modified_ns FROM entries WHERE generation=?1 AND id=?2")
            }
            OrderKey::Accessed if table("entry_properties")? => Some(
                "SELECT accessed_state,accessed_s,accessed_ns FROM entry_properties WHERE generation=?1 AND id=?2",
            ),
            OrderKey::Owner if table("entry_properties")? => {
                Some("SELECT owner FROM entry_properties WHERE generation=?1 AND id=?2")
            }
            OrderKey::Created if table("entry_evidence")? => Some(
                "SELECT CASE WHEN length(proof)<=64 THEN proof END FROM entry_evidence WHERE generation=?1 AND id=?2",
            ),
            _ => None,
        };
        let mut statement = sql.map(|sql| db.prepare(sql)).transpose()?;
        let mut labels: Vec<(Vec<u8>, &[u8])> = owner_labels
            .iter()
            .map(|l| (super::super::properties::owner(l.owner), l.label.as_bytes()))
            .collect();
        labels.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        labels.dedup_by(|a, b| a.0 == b.0);
        let generation = unsigned(self.generation.0);
        let mut records: Vec<Record> = Vec::new();
        let mut memory: Vec<Reservation> = Vec::new();
        let mut charged = 0u64;
        let mut used = 0u64;
        let mut position = 0u64;
        self.visit_matches(|row| {
            if cancel.is_cancelled() {
                return Err(Error::Contract("key order cancelled"));
            }
            let id = row.key.entry.0;
            let (missing, value) = match key {
                OrderKey::Path => (false, position.to_be_bytes().to_vec()),
                OrderKey::Name => {
                    let name = row.path.file_name().unwrap_or(row.path.as_os_str());
                    let mut bytes = name.to_string_lossy().to_lowercase().into_bytes();
                    bytes.push(0);
                    bytes.extend(name.as_encoded_bytes());
                    (false, bytes)
                }
                OrderKey::Kind => {
                    let rank = match row.kind {
                        Kind::Directory => 0,
                        Kind::File => 1,
                        Kind::Symlink => 2,
                        Kind::Special => 3,
                        Kind::Unknown => 4,
                    };
                    let mut bytes = vec![rank];
                    if row.kind == Kind::File
                        && let Some(extension) = row.path.extension()
                    {
                        bytes.extend(extension.to_string_lossy().to_lowercase().into_bytes());
                    }
                    (false, bytes)
                }
                _ => {
                    let Some(statement) = statement.as_mut() else {
                        return Self::push_record(
                            &mut records,
                            Record {
                                missing: true,
                                value: Vec::new(),
                                position,
                                id,
                            },
                            &mut position,
                            (&mut memory, &mut charged, &mut used),
                        );
                    };
                    let mut rows = statement.query(params![generation, unsigned(id)])?;
                    let found = rows.next()?;
                    match (key, found) {
                        (_, None) => (true, Vec::new()),
                        (OrderKey::Allocated, Some(r)) => match opt_number(r, 0)? {
                            Some(n) => (false, n.to_be_bytes().to_vec()),
                            None => (true, Vec::new()),
                        },
                        (OrderKey::Modified, Some(r)) => {
                            time_key(r.get::<_, Option<i64>>(0)?.zip(r.get::<_, Option<u32>>(1)?))
                        }
                        (OrderKey::Accessed, Some(r)) => {
                            let state: i64 = r.get(0)?;
                            time_key(instant(super::super::properties::value(
                                state,
                                time(r.get(1)?, r.get(2)?),
                            )?))
                        }
                        (OrderKey::Created, Some(r)) => {
                            time_key(r.get::<_, Option<Vec<u8>>>(0)?.as_deref().and_then(
                                super::super::differential::NativeEvidence::recorded_creation,
                            ))
                        }
                        (OrderKey::Owner, Some(r)) => {
                            let raw: Vec<u8> = r.get(0)?;
                            match super::super::properties::decode_owner_value(&raw)? {
                                MetadataValue::Known { value, .. } => {
                                    let native = super::super::properties::owner(value);
                                    match labels.binary_search_by(|l| l.0.cmp(&native)) {
                                        Ok(index) => {
                                            let mut bytes = vec![0];
                                            bytes.extend(labels[index].1);
                                            (false, bytes)
                                        }
                                        Err(_) => {
                                            let mut bytes = vec![1];
                                            bytes.extend(native);
                                            (false, bytes)
                                        }
                                    }
                                }
                                _ => (true, Vec::new()),
                            }
                        }
                        _ => (true, Vec::new()),
                    }
                }
            };
            Self::push_record(
                &mut records,
                Record {
                    missing,
                    value,
                    position,
                    id,
                },
                &mut position,
                (&mut memory, &mut charged, &mut used),
            )
        })?;
        drop(statement);
        if records.len() as u64 != self.counts.matches {
            return Err(Error::Contract("key order count mismatch"));
        }
        records.sort_unstable_by(|a, b| {
            a.missing
                .cmp(&b.missing)
                .then_with(|| {
                    let order = a.value.cmp(&b.value);
                    if descending { order.reverse() } else { order }
                })
                .then(a.position.cmp(&b.position))
        });
        let mut writer = Writer::new(&self.workspace)?;
        for (index, record) in records.iter().enumerate() {
            if index % 4096 == 0 && cancel.is_cancelled() {
                return Err(Error::Contract("key order cancelled"));
            }
            writer.push(&unsigned(record.id))?;
        }
        drop(records);
        let result = writer.seal(true)?;
        drop(memory);
        Ok(KeyOrder {
            query: self,
            result,
        })
    }

    fn push_record(
        records: &mut Vec<Record>,
        record: Record,
        position: &mut u64,
        (memory, charged, used): (&mut Vec<Reservation>, &mut u64, &mut u64),
    ) -> Result<bool> {
        *used += record.value.len() as u64 + std::mem::size_of::<Record>() as u64 * 2;
        while *used > *charged {
            memory.push(
                Governor::global()
                    .reserve(Category::Queries, STEP, None)
                    .ok_or(Error::Contract("key order memory budget"))?,
            );
            *charged += STEP;
        }
        records.push(record);
        *position += 1;
        Ok(true)
    }
}

impl KeyOrder<'_, '_> {
    pub fn page(&self, cursor: Option<&Cursor>, reverse: bool) -> Result<Page> {
        self.query.sequence_page(&self.result, cursor, reverse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::queries::tests::fixture;

    fn collect(order: &KeyOrder<'_, '_>) -> Vec<EntryId> {
        let mut ids = Vec::new();
        let mut page = order.page(None, false).unwrap();
        loop {
            ids.extend(page.rows.iter().map(|r| r.key.entry));
            if !page.more {
                break;
            }
            page = order.page(page.next.as_ref(), false).unwrap();
        }
        ids
    }

    #[test]
    fn key_orders_rank_every_match_and_keep_the_query() {
        let (tmp, store) = fixture(450);
        let q = store
            .query(
                GenerationId(1),
                &tmp.path().join("offline"),
                &Default::default(),
                tmp.path(),
                16 * 1024 * 1024,
                &Default::default(),
            )
            .unwrap();
        let mut natural = Vec::new();
        q.for_each_match(|row| {
            natural.push(row.key.entry);
            Ok(true)
        })
        .unwrap();
        let path = q
            .order_by_key(OrderKey::Path, false, &[], &Default::default())
            .unwrap();
        assert_eq!(collect(&path), natural);
        let reverse = q
            .order_by_key(OrderKey::Path, true, &[], &Default::default())
            .unwrap();
        let mut reversed = natural.clone();
        reversed.reverse();
        assert_eq!(collect(&reverse), reversed);
        // Every key ranks each match once, whatever the values recorded.
        for key in [
            OrderKey::Name,
            OrderKey::Allocated,
            OrderKey::Modified,
            OrderKey::Created,
            OrderKey::Accessed,
            OrderKey::Owner,
            OrderKey::Kind,
        ] {
            for descending in [false, true] {
                let order = q
                    .order_by_key(key, descending, &[], &Default::default())
                    .unwrap();
                let mut ids = collect(&order);
                assert_eq!(ids.len(), natural.len(), "{key:?}");
                ids.sort();
                let mut expected = natural.clone();
                expected.sort();
                assert_eq!(ids, expected, "{key:?}");
            }
        }
        // Names compare case aside; the cancelled order leaves the query.
        let names = q
            .order_by_key(OrderKey::Name, false, &[], &Default::default())
            .unwrap();
        let page = names.page(None, false).unwrap();
        let labels: Vec<String> = page
            .rows
            .iter()
            .map(|r| {
                r.path
                    .file_name()
                    .unwrap_or(r.path.as_os_str())
                    .to_string_lossy()
                    .to_lowercase()
            })
            .collect();
        let mut sorted = labels.clone();
        sorted.sort();
        assert_eq!(labels, sorted);
        let cancel = CancellationToken::default();
        cancel.cancel();
        assert!(q.order_by_key(OrderKey::Name, false, &[], &cancel).is_err());
        assert_eq!(collect(&path), natural);
    }
}
