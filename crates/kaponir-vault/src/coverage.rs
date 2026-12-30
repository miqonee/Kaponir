//! Metadata used when reconciling journal decisions with the current rules.
use super::{SqliteVault, VaultError, db, params};

impl SqliteVault {
    /// Rebuild the coverage index without reading any finding excerpts.
    pub fn covered_journal_counts(&self) -> Result<Vec<(i64, i64)>, VaultError> {
        self.covered_journal_page(0, i64::MAX as usize)
    }

    pub fn covered_journal_page(
        &self,
        after: i64,
        limit: usize,
    ) -> Result<Vec<(i64, i64)>, VaultError> {
        self.conn
            .prepare_cached(
                "SELECT id,count FROM journal WHERE id>?1 AND status IN ('masked','kept')
                 ORDER BY id LIMIT ?2",
            )
            .map_err(db)?
            .query_map(params![after, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(db)?
            .collect::<Result<_, _>>()
            .map_err(db)
    }

    pub fn has_journal_rechecks(&self) -> Result<bool, VaultError> {
        self.conn
            .query_row("SELECT EXISTS(SELECT 1 FROM journal_rechecks)", [], |r| {
                r.get(0)
            })
            .map_err(db)
    }

    pub fn journal_rechecks(
        &self,
        after: i64,
        limit: usize,
    ) -> Result<Vec<(i64, [u8; 12])>, VaultError> {
        self.conn
            .prepare_cached(
                "SELECT id,nonce FROM journal_rechecks WHERE id>?1 ORDER BY id LIMIT ?2",
            )
            .map_err(db)?
            .query_map(params![after, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(db)?
            .collect::<Result<_, _>>()
            .map_err(db)
    }

    /// Acknowledge only observations actually checked, including across processes.
    pub fn finish_journal_rechecks(&self, checked: &[(i64, [u8; 12])]) -> Result<(), VaultError> {
        self.transaction(|| {
            let mut stmt = self
                .conn
                .prepare_cached("DELETE FROM journal_rechecks WHERE id=?1 AND nonce=?2")
                .map_err(db)?;
            for (id, nonce) in checked {
                stmt.execute(params![id, nonce]).map_err(db)?;
            }
            Ok(())
        })
    }

    /// Version a group of encrypted links and their journal rows in one
    /// SQLite snapshot. Each link key is prefix + decimal row ID. Both record
    /// writers rotate the nonce even for a repeat in the same clock tick.
    /// Stream metadata only, without collecting or decrypting excerpts.
    pub fn journal_link_revision(
        &self,
        kind: &str,
        prefix: &str,
    ) -> Result<Option<[u8; 32]>, VaultError> {
        let mut query = self
            .conn
            .prepare_cached(
                "SELECT a.id,a.nonce,j.id,j.status,j.count,j.nonce FROM app_records AS a
             LEFT JOIN journal AS j ON j.id=CAST(substr(a.id,length(?2)+1) AS INTEGER)
             WHERE a.kind=?1 ORDER BY a.rowid",
            )
            .map_err(db)?;
        let mut rows = query.query(params![kind, prefix]).map_err(db)?;
        let mut hash = blake3::Hasher::new();
        let mut any = false;
        while let Some(row) = rows.next().map_err(db)? {
            any = true;
            let key = row.get::<_, String>(0).map_err(db)?;
            hash.update(&(key.len() as u64).to_le_bytes());
            hash.update(key.as_bytes());
            hash.update(&row.get::<_, [u8; 12]>(1).map_err(db)?);
            if let Some(id) = row.get::<_, Option<i64>>(2).map_err(db)? {
                hash.update(&[1]);
                hash.update(&id.to_le_bytes());
                let status = row.get::<_, String>(3).map_err(db)?;
                hash.update(&(status.len() as u64).to_le_bytes());
                hash.update(status.as_bytes());
                hash.update(&row.get::<_, i64>(4).map_err(db)?.to_le_bytes());
                hash.update(&row.get::<_, [u8; 12]>(5).map_err(db)?);
            } else {
                hash.update(&[0]);
            }
        }
        Ok(any.then(|| *hash.finalize().as_bytes()))
    }
}
