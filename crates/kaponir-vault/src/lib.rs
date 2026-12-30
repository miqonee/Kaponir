//! Локальный vault на SQLite. Оригиналы и журнал шифруются ChaCha20-Poly1305, поиск идёт
//! по слепому индексу (keyed BLAKE3), поэтому в открытом виде в файле нет ни одного значения.

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use kaponir_core::journal::JournalEntry;
use kaponir_core::vault::{AllocRequest, Resolved, Vault, VaultError, pick_id};
use kaponir_core::{Known, Scope, TokenId};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS entries (
    id INTEGER PRIMARY KEY,
    scope TEXT NOT NULL,
    owner TEXT NOT NULL,
    kind TEXT NOT NULL,
    ident TEXT NOT NULL,
    blind BLOB NOT NULL UNIQUE,
    nonce BLOB NOT NULL,
    ct BLOB NOT NULL,
    created INTEGER NOT NULL,
    UNIQUE (kind, ident)
);
CREATE TABLE IF NOT EXISTS counters (kind TEXT PRIMARY KEY, next INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS reserved (kind TEXT NOT NULL, ident TEXT NOT NULL, PRIMARY KEY (kind, ident));
CREATE TABLE IF NOT EXISTS journal (
    id INTEGER PRIMARY KEY,
    blind BLOB NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    category TEXT NOT NULL,
    recognizer TEXT NOT NULL,
    shape TEXT NOT NULL,
    probability REAL NOT NULL,
    applied TEXT NOT NULL,
    count INTEGER NOT NULL DEFAULT 1,
    first_seen INTEGER NOT NULL,
    last_seen INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    nonce BLOB NOT NULL,
    ct BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS journal_status ON journal(status);
-- Only updated observations need rechecking against an unchanged rule file.
-- Do not duplicate excerpts. A fresh nonce supersedes an in-flight check.
CREATE TABLE IF NOT EXISTS journal_rechecks (
    id INTEGER PRIMARY KEY,
    nonce BLOB NOT NULL
);
CREATE TRIGGER IF NOT EXISTS recheck_observation AFTER UPDATE OF nonce ON journal
WHEN NEW.status IN ('kept','masked')
BEGIN
    INSERT INTO journal_rechecks(id,nonce) VALUES(NEW.id,NEW.nonce)
    ON CONFLICT(id) DO UPDATE SET nonce=excluded.nonce;
END;
CREATE TRIGGER IF NOT EXISTS clear_open_recheck AFTER UPDATE OF status ON journal
WHEN NEW.status NOT IN ('kept','masked')
BEGIN
    DELETE FROM journal_rechecks WHERE id=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS clear_expired_recheck AFTER DELETE ON journal
BEGIN
    DELETE FROM journal_rechecks WHERE id=OLD.id;
END;
CREATE TABLE IF NOT EXISTS sessions (
    blind BLOB PRIMARY KEY,
    updated INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ct BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS chat_commands (
    blind BLOB PRIMARY KEY,
    updated INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ct BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS traffic_events (
    id INTEGER PRIMARY KEY,
    created INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ct BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS traffic_images (
    event INTEGER NOT NULL,
    attachment TEXT NOT NULL,
    original INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    mime TEXT NOT NULL,
    size INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ct BLOB NOT NULL,
    PRIMARY KEY (event, attachment, original)
);
CREATE INDEX IF NOT EXISTS traffic_images_expires ON traffic_images(expires);
CREATE TRIGGER IF NOT EXISTS rotate_traffic_images AFTER DELETE ON traffic_events
BEGIN
    DELETE FROM traffic_images WHERE event=OLD.id;
END;
CREATE TABLE IF NOT EXISTS session_titles (
    tag TEXT PRIMARY KEY,
    started_ms INTEGER NOT NULL,
    request INTEGER NOT NULL,
    nonce BLOB NOT NULL,
    ct BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS app_records (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    nonce BLOB NOT NULL,
    ct BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS app_records_kind ON app_records(kind);
CREATE TABLE IF NOT EXISTS learning_question_deadlines (
    job_id TEXT PRIMARY KEY,
    deadline INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS learning_questions_due ON learning_question_deadlines(deadline);
CREATE TABLE IF NOT EXISTS finding_review_queue (finding_key TEXT PRIMARY KEY NOT NULL);
BEGIN IMMEDIATE;
-- Rule names, decisions and pending jobs can outlive a journal row. Keep
-- a high-water mark without rewriting encrypted rows or changing existing IDs.
CREATE TABLE IF NOT EXISTS journal_sequence (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1), last_id INTEGER NOT NULL
);
INSERT INTO journal_sequence(singleton, last_id)
SELECT 1, max(
    coalesce((SELECT max(id) FROM journal),0),
    coalesce((SELECT max(CAST(substr(id,length('review-decision:detector:')+1) AS INTEGER))
              FROM app_records WHERE id GLOB 'review-decision:detector:[0-9]*'),0),
    coalesce((SELECT max(CAST(substr(id,length('review-owner:detector:')+1) AS INTEGER))
              FROM app_records WHERE id GLOB 'review-owner:detector:[0-9]*'),0)
) WHERE NOT EXISTS (SELECT 1 FROM journal_sequence);
CREATE TRIGGER IF NOT EXISTS advance_journal_sequence AFTER INSERT ON journal
BEGIN
    UPDATE journal_sequence SET last_id=max(last_id,NEW.id) WHERE singleton=1;
END;
CREATE TRIGGER IF NOT EXISTS expire_journal_ownership AFTER DELETE ON journal
BEGIN
    DELETE FROM finding_review_queue WHERE finding_key='detector:' || OLD.id;
    DELETE FROM app_records WHERE id IN (
        'review-covered:detector:' || OLD.id, 'review-decision:detector:' || OLD.id, 'review-deferred:detector:' || OLD.id,
        'review-owner:detector:' || OLD.id || ':global',
        'review-owner:detector:' || OLD.id || ':team',
        'review-owner:detector:' || OLD.id || ':personal'
    );
END;
DROP TRIGGER IF EXISTS queue_new_journal_finding;
CREATE TRIGGER IF NOT EXISTS queue_new_journal_finding_v2 AFTER INSERT ON journal
WHEN NEW.category != 'credential'
    AND EXISTS (SELECT 1 FROM meta WHERE key = 'private:review:automatic')
    AND NOT EXISTS (SELECT 1 FROM meta WHERE key = 'private:review:detector-deferred')
BEGIN
    INSERT OR IGNORE INTO finding_review_queue (finding_key) VALUES ('detector:' || NEW.id);
END;
COMMIT;
"#;

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn db(e: rusqlite::Error) -> VaultError {
    VaultError::Storage(e.to_string())
}

fn ident(id: &TokenId) -> String {
    match id {
        TokenId::Num(n) => format!("n:{n}"),
        TokenId::Hash(h) => format!("h:{h}"),
        TokenId::Surrogate(s) => format!("s:{s}"),
    }
}

#[derive(Serialize, Deserialize)]
struct EntryPayload {
    original: String,
    canonical: String,
}

#[derive(Serialize, Deserialize)]
struct JournalPayload {
    value: String,
    context: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_span: Option<[usize; 2]>,
    evidence: Vec<kaponir_core::Evidence>,
}

#[derive(Clone, Debug, Serialize)]
pub struct JournalRow {
    pub id: i64,
    pub kind: String,
    pub category: String,
    pub recognizer: String,
    pub shape: String,
    pub probability: f64,
    /// Исходный вердикт детектора (`uncertain` — спорно).
    pub verdict: String,
    /// Действие, применённое по глобальной политике (`mask` или `keep`).
    pub applied: String,
    /// Рекомендуемый контур сохранения правила (`global`, `team`, `personal`).
    pub recommended_scope: String,
    pub count: i64,
    pub first_seen: i64,
    pub last_seen: i64,
    pub status: String,
    pub value: String,
    pub context: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_span: Option<[usize; 2]>,
    pub evidence: Vec<kaponir_core::Evidence>,
}

/// Решения по журналу: каждое становится правилом (CLI `kaponir review` и Web UI).
impl JournalRow {
    /// Aggregated rows keep only the latest excerpt. Expand a label only for a single occurrence.
    pub fn domain_target(&self) -> Option<&str> {
        let span = if self.count == 1 {
            self.context_span
        } else {
            None
        };
        kaponir_core::rules::domain_target(&self.value, &self.context, span)
    }

    /// «Всегда маскировать» с типом `kind` (по умолчанию — найденный детектором).
    pub fn mask_rule(&self, kind: Option<&str>) -> kaponir_core::rules::Rule {
        kaponir_core::rules::Rule {
            id: format!("review-{}", self.id),
            kind: kind.unwrap_or(&self.kind).to_ascii_uppercase(),
            value: Some(self.value.clone()),
            category: Some(kaponir_core::kinds::category(kind.unwrap_or(&self.kind))),
            note: format!("kaponir review: {} ×{}", self.recognizer, self.count),
            ..kaponir_core::rules::Rule::default()
        }
    }

    /// «Никогда не маскировать».
    pub fn keep_rule(&self) -> kaponir_core::rules::Rule {
        kaponir_core::rules::Rule {
            id: format!("review-{}", self.id),
            kind: "KEEP".into(),
            action: kaponir_core::rules::RuleAction::Keep,
            value: Some(self.value.clone()),
            note: format!("kaponir review: {} ×{}", self.recognizer, self.count),
            ..kaponir_core::rules::Rule::default()
        }
    }

    /// Покрывает ли шаблон (`is_match` — полное совпадение) значение или слово контекста,
    /// в которое оно входит.
    pub fn covered_by(&self, is_match: impl Fn(&str) -> bool) -> bool {
        is_match(&self.value)
            || self
                .context
                .split(|c: char| c.is_whitespace() || "/\"'=:,".contains(c))
                .any(|w| is_match(w) && w.contains(self.value.as_str()))
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Stats {
    pub entries: i64,
    pub reserved: i64,
    pub journal_open: i64,
    pub journal_total: i64,
}

/// Opaque lookup for a specific masking session. Queued work can be resumed
/// without copying the client session identifier or its remembered values.
#[derive(Clone, Serialize, Deserialize)]
pub struct SessionRef(Vec<u8>);

pub struct SqliteVault {
    conn: Connection,
    cipher: ChaCha20Poly1305,
    blind_key: [u8; 32],
}

impl SqliteVault {
    pub fn open(path: &Path, master: &[u8; 32]) -> Result<Self, VaultError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| VaultError::Storage(e.to_string()))?;
        }
        Self::init(Connection::open(path).map_err(db)?, master)
    }

    pub fn open_in_memory(master: &[u8; 32]) -> Result<Self, VaultError> {
        Self::init(Connection::open_in_memory().map_err(db)?, master)
    }

    fn init(conn: Connection, master: &[u8; 32]) -> Result<Self, VaultError> {
        conn.execute_batch(SCHEMA).map_err(db)?;
        let enc = blake3::derive_key("anon vault enc v1", master);
        let v = Self {
            conn,
            cipher: ChaCha20Poly1305::new_from_slice(&enc)
                .map_err(|e| VaultError::Crypto(e.to_string()))?,
            blind_key: blake3::derive_key("anon vault blind v1", master),
        };
        v.check_key()?;
        Ok(v)
    }

    /// Защита от открытия vault чужим ключом: иначе записи молча раздвоятся.
    fn check_key(&self) -> Result<(), VaultError> {
        let check = self.blind(&["key-check"]);
        let stored: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = 'key_check'", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db)?;
        match stored {
            Some(s) if s != check => Err(VaultError::Crypto("wrong vault key".into())),
            Some(_) => Ok(()),
            None => {
                self.conn
                    .execute(
                        "INSERT INTO meta (key, value) VALUES ('key_check', ?1)",
                        params![check],
                    )
                    .map_err(db)?;
                Ok(())
            }
        }
    }

    fn blind(&self, parts: &[&str]) -> Vec<u8> {
        let mut h = blake3::Hasher::new_keyed(&self.blind_key);
        for p in parts {
            h.update(&(p.len() as u64).to_le_bytes());
            h.update(p.as_bytes());
        }
        h.finalize().as_bytes().to_vec()
    }

    /// Opaque application key for an exact conflict receipt. Like other blind
    /// indexes, it is vault-local and resistant to offline guesses without the key.
    pub fn review_conflict_fingerprint(&self, parts: &[&str]) -> String {
        let mut key = Vec::with_capacity(parts.len() + 1);
        key.push("review-conflict-memory-v1");
        key.extend_from_slice(parts);
        blake3::Hash::from_bytes(self.blind(&key).try_into().expect("32 byte blind digest"))
            .to_hex()
            .to_string()
    }

    fn seal(&self, plaintext: &[u8], aad: &[u8]) -> Result<(Vec<u8>, Vec<u8>), VaultError> {
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).map_err(|e| VaultError::Crypto(e.to_string()))?;
        let ct = self
            .cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|e| VaultError::Crypto(e.to_string()))?;
        Ok((nonce.to_vec(), ct))
    }

    fn unseal(&self, nonce: &[u8], ct: &[u8], aad: &[u8]) -> Result<Vec<u8>, VaultError> {
        let nonce: [u8; 12] = nonce
            .try_into()
            .map_err(|_| VaultError::Crypto("bad nonce".into()))?;
        self.cipher
            .decrypt(&Nonce::from(nonce), Payload { msg: ct, aad })
            .map_err(|_| {
                VaultError::Crypto("decryption failed (wrong key or corrupted vault)".into())
            })
    }

    /// Encrypted application settings, separated from token mappings by AAD.
    pub fn put_app_record(&self, id: &str, kind: &str, data: &[u8]) -> Result<(), VaultError> {
        let aad = format!("app:{kind}:{id}");
        let (nonce, ct) = self.seal(data, aad.as_bytes())?;
        self.conn.execute("INSERT INTO app_records(id,kind,nonce,ct) VALUES(?1,?2,?3,?4) ON CONFLICT(id) DO UPDATE SET kind=excluded.kind,nonce=excluded.nonce,ct=excluded.ct", params![id,kind,nonce,ct]).map_err(db)?;
        Ok(())
    }

    pub fn app_record(&self, id: &str) -> Result<Option<Vec<u8>>, VaultError> {
        let row: Option<(String, Vec<u8>, Vec<u8>)> = self
            .conn
            .prepare_cached("SELECT kind,nonce,ct FROM app_records WHERE id=?1")
            .map_err(db)?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()
            .map_err(db)?;
        row.map(|(kind, nonce, ct)| self.unseal(&nonce, &ct, format!("app:{kind}:{id}").as_bytes()))
            .transpose()
    }

    pub fn app_records(
        &self,
        kind: &str,
        limit: usize,
    ) -> Result<Vec<(String, Vec<u8>)>, VaultError> {
        self.app_record_list(kind, limit, false, |_| true)
    }

    /// Walk a kind by stable insertion order, even when earlier records
    /// change kind between pages. Start the cursor at zero.
    pub fn app_records_page(
        &self,
        kind: &str,
        cursor: &mut i64,
        limit: usize,
    ) -> Result<Vec<(String, Vec<u8>)>, VaultError> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT rowid,id,nonce,ct FROM app_records
             WHERE kind=?1 AND rowid>?2 ORDER BY rowid LIMIT ?3",
            )
            .map_err(db)?;
        let mut next = *cursor;
        let mut rows = stmt.query(params![kind, next, limit as i64]).map_err(db)?;
        let mut page = Vec::new();
        while let Some(row) = rows.next().map_err(db)? {
            next = row.get(0).map_err(db)?;
            let id: String = row.get(1).map_err(db)?;
            let nonce: Vec<u8> = row.get(2).map_err(db)?;
            let ct: Vec<u8> = row.get(3).map_err(db)?;
            let data = self.unseal(&nonce, &ct, format!("app:{kind}:{id}").as_bytes())?;
            page.push((id, data));
        }
        *cursor = next;
        Ok(page)
    }

    pub fn app_records_recent(
        &self,
        kind: &str,
        limit: usize,
    ) -> Result<Vec<(String, Vec<u8>)>, VaultError> {
        self.app_record_list(kind, limit, true, |_| true)
    }

    /// Filter by existing record IDs before reading encrypted payloads.
    pub fn app_records_matching(
        &self,
        kind: &str,
        accept: impl Fn(&str) -> bool,
    ) -> Result<Vec<(String, Vec<u8>)>, VaultError> {
        self.app_record_list(kind, i64::MAX as usize, false, accept)
    }

    fn app_record_list(
        &self,
        kind: &str,
        limit: usize,
        recent: bool,
        accept: impl Fn(&str) -> bool,
    ) -> Result<Vec<(String, Vec<u8>)>, VaultError> {
        let sql = if recent {
            "SELECT id,nonce,ct FROM app_records WHERE kind=?1 ORDER BY rowid DESC LIMIT ?2"
        } else {
            "SELECT id,nonce,ct FROM app_records WHERE kind=?1 ORDER BY rowid LIMIT ?2"
        };
        let mut stmt = self.conn.prepare(sql).map_err(db)?;
        let mut rows = stmt.query(params![kind, limit as i64]).map_err(db)?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(db)? {
            let id = row.get::<_, String>(0).map_err(db)?;
            if !accept(&id) {
                continue;
            }
            let nonce = row.get::<_, Vec<u8>>(1).map_err(db)?;
            let ct = row.get::<_, Vec<u8>>(2).map_err(db)?;
            let data = self.unseal(&nonce, &ct, format!("app:{kind}:{id}").as_bytes())?;
            out.push((id, data));
        }
        Ok(out)
    }

    /// Rewrites, including state changes, get a fresh nonce in put_app_record.
    /// Keep the same order as app_records_recent.
    pub fn app_record_versions(&self, kind: &str) -> Result<Vec<(String, [u8; 12])>, VaultError> {
        self.conn
            .prepare_cached("SELECT id,nonce FROM app_records WHERE kind=?1 ORDER BY rowid DESC")
            .map_err(db)?
            .query_map([kind], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(db)?
            .collect::<Result<_, _>>()
            .map_err(db)
    }

    pub fn app_records_by_id(&self, ids: &[&str]) -> Result<Vec<(String, Vec<u8>)>, VaultError> {
        let mut records = Vec::new();
        for chunk in ids.chunks(256) {
            let params = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let mut query = self
                .conn
                .prepare_cached(&format!(
                    "SELECT id,kind,nonce,ct FROM app_records WHERE id IN ({params})"
                ))
                .map_err(db)?;
            let mut rows = query.query(rusqlite::params_from_iter(chunk)).map_err(db)?;
            while let Some(row) = rows.next().map_err(db)? {
                let id: String = row.get(0).map_err(db)?;
                let kind: String = row.get(1).map_err(db)?;
                let data = self.unseal(
                    &row.get::<_, Vec<u8>>(2).map_err(db)?,
                    &row.get::<_, Vec<u8>>(3).map_err(db)?,
                    format!("app:{kind}:{id}").as_bytes(),
                )?;
                records.push((id, data));
            }
        }
        Ok(records)
    }

    pub fn app_record_ids(&self, kind: &str) -> Result<Vec<String>, VaultError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM app_records WHERE kind=?1")
            .map_err(db)?;
        stmt.query_map([kind], |row| row.get(0))
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)
    }

    pub fn app_record_count(&self, kind: &str) -> Result<usize, VaultError> {
        self.conn
            .query_row(
                "SELECT count(*) FROM app_records WHERE kind=?1",
                [kind],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n as usize)
            .map_err(db)
    }

    /// The scheduler polls this small index without decrypting buffered conversation text.
    pub fn set_question_deadline(
        &self,
        job: &str,
        deadline: Option<u64>,
    ) -> Result<(), VaultError> {
        if let Some(time) = deadline {
            self.conn.execute("INSERT INTO learning_question_deadlines(job_id,deadline) VALUES(?1,?2) ON CONFLICT(job_id) DO UPDATE SET deadline=excluded.deadline", params![job, i64::try_from(time).unwrap_or(i64::MAX)]).map_err(db)?;
        } else {
            self.conn
                .execute(
                    "DELETE FROM learning_question_deadlines WHERE job_id=?1",
                    [job],
                )
                .map_err(db)?;
        }
        Ok(())
    }

    pub fn due_questions(&self, now: u64, limit: usize) -> Result<Vec<String>, VaultError> {
        let mut stmt = self.conn.prepare_cached("SELECT job_id FROM learning_question_deadlines WHERE deadline<=?1 ORDER BY deadline,job_id LIMIT ?2").map_err(db)?;
        stmt.query_map(
            params![i64::try_from(now).unwrap_or(i64::MAX), limit as i64],
            |row| row.get(0),
        )
        .map_err(db)?
        .collect::<Result<_, _>>()
        .map_err(db)
    }

    pub fn app_record_size(&self, id: &str) -> Result<usize, VaultError> {
        self.conn
            .query_row(
                "SELECT length(ct)+length(nonce) FROM app_records WHERE id=?1",
                [id],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map(|n| n.unwrap_or(0) as usize)
            .map_err(db)
    }

    pub fn app_record_bytes(&self, kind: &str) -> Result<usize, VaultError> {
        self.conn
            .query_row(
                "SELECT coalesce(sum(length(ct)+length(nonce)),0) FROM app_records WHERE kind=?1",
                [kind],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n as usize)
            .map_err(db)
    }

    pub fn delete_app_record(&self, id: &str) -> Result<(), VaultError> {
        self.conn
            .execute("DELETE FROM app_records WHERE id=?1", [id])
            .map_err(db)?;
        Ok(())
    }

    pub fn set_private_setting(&self, name: &str, value: &[u8]) -> Result<(), VaultError> {
        let key = format!("private:{name}");
        let (nonce, ct) = self.seal(value, key.as_bytes())?;
        let blob = [nonce, ct].concat();
        self.conn
            .execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                params![key, blob],
            )
            .map_err(db)?;
        Ok(())
    }

    pub fn delete_private_setting(&self, name: &str) -> Result<(), VaultError> {
        self.conn
            .execute(
                "DELETE FROM meta WHERE key = ?1",
                [format!("private:{name}")],
            )
            .map_err(db)?;
        Ok(())
    }

    pub fn private_setting(&self, name: &str) -> Result<Option<Vec<u8>>, VaultError> {
        let key = format!("private:{name}");
        let blob: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [&key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db)?;
        blob.map(|b| {
            if b.len() < 12 {
                return Err(VaultError::Crypto("invalid private setting".into()));
            }
            self.unseal(&b[..12], &b[12..], key.as_bytes())
        })
        .transpose()
    }

    /// One immediate write transaction. The guard rolls back on early return,
    /// commit failure or unwind. Preserve the caller's typed application errors.
    pub fn transaction<T, E: From<VaultError>>(
        &self,
        write: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(db)?;
        let result = write()?;
        tx.commit().map_err(db)?;
        Ok(result)
    }

    pub fn begin(&self) -> Result<(), VaultError> {
        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(db)
    }

    pub fn commit(&self) -> Result<(), VaultError> {
        self.conn.execute_batch("COMMIT").map_err(db)
    }

    pub fn rollback(&self) -> Result<(), VaultError> {
        self.conn.execute_batch("ROLLBACK").map_err(db)
    }

    fn taken(&self, kind: &str, id: &TokenId) -> Result<bool, VaultError> {
        let i = ident(id);
        let n: i64 = self
            .conn
            .query_row(
                "SELECT (SELECT COUNT(*) FROM entries WHERE kind = ?1 AND ident = ?2)
                      + (SELECT COUNT(*) FROM reserved WHERE kind = ?1 AND ident = ?2)",
                params![kind, i],
                |r| r.get(0),
            )
            .map_err(db)?;
        Ok(n > 0)
    }

    pub fn stats(&self) -> Result<Stats, VaultError> {
        let q = |sql: &str| -> Result<i64, VaultError> {
            self.conn.query_row(sql, [], |r| r.get(0)).map_err(db)
        };
        Ok(Stats {
            entries: q("SELECT COUNT(*) FROM entries")?,
            reserved: q("SELECT COUNT(*) FROM reserved")?,
            journal_open: q("SELECT COUNT(*) FROM journal WHERE status = 'open'")?,
            journal_total: q("SELECT COUNT(*) FROM journal")?,
        })
    }

    /// Журнал спорных решений, самые частые сначала.
    pub fn journal(
        &self,
        status: Option<&str>,
        limit: usize,
    ) -> Result<Vec<JournalRow>, VaultError> {
        match status {
            Some(status) => self.journal_rows(
                "WHERE status = ?1 ORDER BY count DESC, last_seen DESC LIMIT ?2",
                params![status, limit as i64],
            ),
            None => self.journal_rows(
                "ORDER BY count DESC, last_seen DESC LIMIT ?1",
                [limit as i64],
            ),
        }
    }

    /// Sort the history catalog without reading any decided detector excerpt.
    pub fn decided_journal_clocks(&self) -> Result<Vec<(i64, i64)>, VaultError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id, last_seen FROM journal WHERE status != 'open'")
            .map_err(db)?;
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)
    }

    /// Rebuild the coverage index without reading any finding excerpts.
    pub fn covered_journal_counts(&self) -> Result<Vec<(i64, i64)>, VaultError> {
        self.conn
            .prepare_cached("SELECT id,count FROM journal WHERE status IN ('masked','kept')")
            .map_err(db)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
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

    /// Only read the journal metadata needed to invalidate compact history rows.
    pub fn journal_finding_versions(&self) -> Result<Vec<(i64, String, [u8; 12])>, VaultError> {
        self.conn
            .prepare_cached("SELECT id,status,nonce FROM journal")
            .map_err(db)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(db)?
            .collect::<Result<_, _>>()
            .map_err(db)
    }

    /// The encrypted excerpt is rewritten on every observation, even when
    /// last_seen has not advanced. Closed rows are tracked separately.
    pub fn open_journal_versions(&self) -> Result<Vec<(i64, [u8; 12])>, VaultError> {
        self.conn.prepare_cached("SELECT id,nonce FROM journal WHERE status='open' ORDER BY count DESC, last_seen DESC")
            .map_err(db)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(db)?
            .collect::<Result<_, _>>()
            .map_err(db)
    }

    pub fn journal_states_by_id(
        &self,
        ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, String>, VaultError> {
        let mut states = std::collections::HashMap::new();
        for chunk in ids.chunks(256) {
            let params = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let mut query = self
                .conn
                .prepare_cached(&format!(
                    "SELECT id,status FROM journal WHERE id IN ({params})"
                ))
                .map_err(db)?;
            let mut rows = query.query(rusqlite::params_from_iter(chunk)).map_err(db)?;
            while let Some(row) = rows.next().map_err(db)? {
                states.insert(row.get(0).map_err(db)?, row.get(1).map_err(db)?);
            }
        }
        Ok(states)
    }

    /// Fetch selected IDs only, and keep below SQLite's historical parameter limit.
    pub fn journal_rows_by_id(&self, ids: &[i64]) -> Result<Vec<JournalRow>, VaultError> {
        let mut rows = Vec::new();
        for chunk in ids.chunks(256) {
            let params = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            rows.extend(self.journal_rows(
                &format!("WHERE id IN ({params})"),
                rusqlite::params_from_iter(chunk),
            )?);
        }
        Ok(rows)
    }

    /// Filter on public metadata before decrypting excerpts.
    pub fn open_journal_by_shape(
        &self,
        shape: &str,
        kind: Option<&str>,
    ) -> Result<Vec<JournalRow>, VaultError> {
        self.journal_rows(
            "WHERE status = 'open' AND shape = ?1 AND (?2 IS NULL OR kind = ?2)",
            params![shape, kind],
        )
    }

    /// Fetch one finding for review without decrypting the entire journal.
    pub fn journal_row(&self, id: i64) -> Result<Option<JournalRow>, VaultError> {
        Ok(self.journal_rows("WHERE id = ?1", [id])?.pop())
    }

    /// Called in the same transaction as the analysis settings update.
    pub fn set_automatic_finding_review(&self, enabled: bool) -> Result<(), VaultError> {
        if enabled {
            self.set_private_setting("review:automatic", b"1")?;
        } else {
            self.delete_private_setting("review:automatic")?;
            self.clear_finding_reviews()?;
        }
        Ok(())
    }

    pub fn clear_finding_reviews(&self) -> Result<(), VaultError> {
        self.conn
            .execute("DELETE FROM finding_review_queue", [])
            .map_err(db)?;
        Ok(())
    }

    pub fn set_queue_detector_findings(&self, enabled: bool) -> Result<(), VaultError> {
        if enabled {
            self.delete_private_setting("review:detector-deferred")
        } else {
            self.set_private_setting("review:detector-deferred", b"1")
        }
    }

    pub fn queue_finding_review(&self, key: &str) -> Result<(), VaultError> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO finding_review_queue (finding_key)
                 SELECT ?1 WHERE EXISTS (SELECT 1 FROM meta WHERE key = 'private:review:automatic')",
                [key],
            )
            .map_err(db)?;
        Ok(())
    }

    pub fn pending_finding_reviews(&self, limit: usize) -> Result<Vec<String>, VaultError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT finding_key FROM finding_review_queue ORDER BY rowid LIMIT ?1")
            .map_err(db)?;
        stmt.query_map([limit as i64], |row| row.get(0))
            .map_err(db)?
            .collect::<Result<_, _>>()
            .map_err(db)
    }

    pub fn dequeue_finding_reviews(&self, keys: &[String]) -> Result<(), VaultError> {
        let mut stmt = self
            .conn
            .prepare_cached("DELETE FROM finding_review_queue WHERE finding_key = ?1")
            .map_err(db)?;
        for key in keys {
            stmt.execute([key]).map_err(db)?;
        }
        Ok(())
    }

    fn journal_rows(
        &self,
        clause: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<JournalRow>, VaultError> {
        let sql = format!("SELECT id, kind, category, recognizer, shape, probability, applied, count, first_seen, last_seen,
                                    status, nonce, ct FROM journal {clause}");
        let mut stmt = self.conn.prepare_cached(&sql).map_err(db)?;
        let rows = stmt
            .query_map(params, |r| {
                let kind: String = r.get(1)?;
                let recommended_scope = kaponir_core::s1::default_scope_for_kind(&kind)
                    .as_str()
                    .to_string();
                Ok((
                    JournalRow {
                        id: r.get(0)?,
                        kind,
                        category: r.get(2)?,
                        recognizer: r.get(3)?,
                        shape: r.get(4)?,
                        probability: r.get(5)?,
                        verdict: "uncertain".into(),
                        applied: r.get(6)?,
                        recommended_scope,
                        count: r.get(7)?,
                        first_seen: r.get(8)?,
                        last_seen: r.get(9)?,
                        status: r.get(10)?,
                        value: String::new(),
                        context: String::new(),
                        context_span: None,
                        evidence: Vec::new(),
                    },
                    r.get::<_, Vec<u8>>(11)?,
                    r.get::<_, Vec<u8>>(12)?,
                ))
            })
            .map_err(db)?;
        let mut out = Vec::new();
        for row in rows {
            let (mut j, nonce, ct) = row.map_err(db)?;
            let plain = self.unseal(&nonce, &ct, format!("journal:{}", j.kind).as_bytes())?;
            let p: JournalPayload =
                serde_json::from_slice(&plain).map_err(|e| VaultError::Other(e.to_string()))?;
            j.value = p.value;
            j.context = p.context;
            j.context_span = p.context_span;
            j.evidence = p.evidence;
            out.push(j);
        }
        Ok(out)
    }

    /// Include legacy rule IDs retained in TOML after a purge on an older release.
    pub fn reserve_journal_ids_through(&self, id: i64) -> Result<(), VaultError> {
        self.conn
            .execute(
                "UPDATE journal_sequence SET last_id=?1 WHERE singleton=1 AND last_id<?1",
                [id],
            )
            .map_err(db)?;
        Ok(())
    }

    pub fn set_journal_status(&self, id: i64, status: &str) -> Result<bool, VaultError> {
        let n = self
            .conn
            .execute(
                "UPDATE journal SET status = ?2 WHERE id = ?1",
                params![id, status],
            )
            .map_err(db)?;
        Ok(n > 0)
    }

    /// Metadata only; event summaries must not decrypt values just to display review state.
    pub fn journal_states(&self) -> Result<std::collections::HashMap<i64, String>, VaultError> {
        let mut statement = self
            .conn
            .prepare("SELECT id,status FROM journal")
            .map_err(db)?;
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(db)?
            .collect::<Result<_, _>>()
            .map_err(db)
    }

    /// Память сессии прокси: значения, уже замаскированные или восстановленные в разговоре.
    /// Переживает перезапуск, иначе восстановленный оригинал ушёл бы из истории открытым.
    pub fn load_session(&self, id: &str) -> Result<Vec<Known>, VaultError> {
        self.load_session_ref(&self.session_ref(id))
    }

    pub fn session_ref(&self, id: &str) -> SessionRef {
        SessionRef(self.blind(&["session", id]))
    }

    pub fn load_session_ref(&self, session: &SessionRef) -> Result<Vec<Known>, VaultError> {
        let blind = &session.0;
        let row: Option<(Vec<u8>, Vec<u8>)> = self
            .conn
            .query_row(
                "SELECT nonce, ct FROM sessions WHERE blind = ?1",
                params![blind],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db)?;
        let Some((nonce, ct)) = row else {
            return Ok(Vec::new());
        };
        let plain = self.unseal(&nonce, &ct, blind)?;
        serde_json::from_slice(&plain).map_err(|e| VaultError::Other(e.to_string()))
    }

    /// Bounded, deduplicated values for the authenticated session-memory audit.
    pub fn session_values(&self, limit: usize) -> Result<Vec<Known>, VaultError> {
        let mut statement = self
            .conn
            .prepare("SELECT blind, nonce, ct FROM sessions ORDER BY updated DESC LIMIT 8192")
            .map_err(db)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })
            .map_err(db)?;
        let mut values = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for row in rows {
            let (blind, nonce, ct) = row.map_err(db)?;
            let bytes = self.unseal(&nonce, &ct, &blind)?;
            let known: Vec<Known> =
                serde_json::from_slice(&bytes).map_err(|e| VaultError::Other(e.to_string()))?;
            for value in known {
                if seen.insert(value.clone()) {
                    values.push(value);
                }
                if values.len() >= limit {
                    return Ok(values);
                }
            }
        }
        Ok(values)
    }

    /// Remove matching entries from session memory while preserving token resolution and session age.
    /// The caller holds a transaction across this operation and the audit settings update.
    pub fn forget_session_values(&self, forget: impl Fn(&Known) -> bool) -> Result<(), VaultError> {
        let mut scan = self
            .conn
            .prepare("SELECT blind, nonce, ct FROM sessions ORDER BY blind")
            .map_err(db)?;
        let mut rows = scan.query([]).map_err(db)?;
        let mut update = self
            .conn
            .prepare("UPDATE sessions SET nonce = ?2, ct = ?3 WHERE blind = ?1")
            .map_err(db)?;
        while let Some(row) = rows.next().map_err(db)? {
            let blind: Vec<u8> = row.get(0).map_err(db)?;
            let nonce: Vec<u8> = row.get(1).map_err(db)?;
            let ct: Vec<u8> = row.get(2).map_err(db)?;
            let bytes = self.unseal(&nonce, &ct, &blind)?;
            let mut known: Vec<Known> =
                serde_json::from_slice(&bytes).map_err(|e| VaultError::Other(e.to_string()))?;
            let previous = known.len();
            known.retain(|k| !forget(k));
            if previous != known.len() {
                let payload =
                    serde_json::to_vec(&known).map_err(|e| VaultError::Other(e.to_string()))?;
                let (nonce, ct) = self.seal(&payload, &blind)?;
                update.execute(params![blind, nonce, ct]).map_err(db)?;
            }
        }
        Ok(())
    }

    pub fn save_session(&self, id: &str, known: &[Known]) -> Result<(), VaultError> {
        let SessionRef(blind) = self.session_ref(id);
        let payload = serde_json::to_vec(known).map_err(|e| VaultError::Other(e.to_string()))?;
        let (nonce, ct) = self.seal(&payload, &blind)?;
        self.conn
            .execute(
                "INSERT INTO sessions (blind, updated, nonce, ct) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(blind) DO UPDATE SET updated = ?2, nonce = ?3, ct = ?4",
                params![blind, now(), nonce, ct],
            )
            .map_err(db)?;
        Ok(())
    }

    /// Command receipts use a different encryption context from ordinary session memory.
    pub fn chat_commands(&self, id: &str) -> Result<Option<Vec<u8>>, VaultError> {
        let blind = self.blind(&["chat-commands", id]);
        let row = self
            .conn
            .query_row(
                "SELECT nonce, ct FROM chat_commands WHERE blind = ?1",
                [&blind],
                |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )
            .optional()
            .map_err(db)?;
        let Some((nonce, ct)) = row else {
            return Ok(None);
        };
        self.conn
            .execute(
                "UPDATE chat_commands SET updated = ?2 WHERE blind = ?1 AND updated < ?2 - 60",
                params![blind, now()],
            )
            .map_err(db)?;
        Ok(Some(self.unseal(&nonce, &ct, &blind)?))
    }

    pub fn save_chat_commands(&self, id: &str, data: &[u8]) -> Result<(), VaultError> {
        let blind = self.blind(&["chat-commands", id]);
        let (nonce, ct) = self.seal(data, &blind)?;
        self.conn.execute(
            "INSERT INTO chat_commands (blind, updated, nonce, ct) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(blind) DO UPDATE SET updated = excluded.updated, nonce = excluded.nonce, ct = excluded.ct",
            params![blind, now(), nonce, ct],
        ).map_err(db)?;
        Ok(())
    }

    /// Удаляет память сессий, не обновлявшихся `max_age_secs`.
    pub fn purge_sessions(&self, max_age_secs: i64) -> Result<usize, VaultError> {
        let cutoff = now() - max_age_secs;
        self.conn
            .execute("DELETE FROM chat_commands WHERE updated < ?1", [cutoff])
            .map_err(db)?;
        self.conn
            .execute(
                "DELETE FROM session_titles WHERE started_ms < ?1",
                [cutoff.saturating_mul(1000)],
            )
            .map_err(db)?;
        self.conn
            .execute("DELETE FROM sessions WHERE updated < ?1", [cutoff])
            .map_err(db)
    }

    /// The opaque traffic tag identifies the chat. A slow earlier naming call
    /// cannot overwrite a later one, even across a proxy restart.
    pub fn save_session_title(
        &self,
        tag: &str,
        started_ms: u64,
        request: u64,
        title: &str,
    ) -> Result<(), VaultError> {
        let started_ms = i64::try_from(started_ms).map_err(|e| VaultError::Other(e.to_string()))?;
        let request = i64::try_from(request).map_err(|e| VaultError::Other(e.to_string()))?;
        let aad = format!("title:{tag}:{started_ms}:{request}");
        let (nonce, ct) = self.seal(title.as_bytes(), aad.as_bytes())?;
        self.conn.execute(
            "INSERT INTO session_titles(tag, started_ms, request, nonce, ct) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(tag) DO UPDATE SET started_ms=excluded.started_ms, request=excluded.request, nonce=excluded.nonce, ct=excluded.ct
             WHERE (excluded.started_ms, excluded.request) >= (session_titles.started_ms, session_titles.request)",
            params![tag, started_ms, request, nonce, ct],
        ).map_err(db)?;
        Ok(())
    }

    /// One indexed lookup for the sessions in this dashboard snapshot. The
    /// JSON parameter binds the entire ID list without a variable SQL string.
    pub fn session_titles(&self, tags: &[&str]) -> Result<BTreeMap<String, String>, VaultError> {
        let mut titles = BTreeMap::new();
        if tags.is_empty() {
            return Ok(titles);
        }
        let tags = serde_json::to_string(tags).map_err(|e| VaultError::Other(e.to_string()))?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT tag, started_ms, request, nonce, ct FROM session_titles WHERE tag IN (SELECT value FROM json_each(?1))"
        ).map_err(db)?;
        let mut rows = stmt.query([tags]).map_err(db)?;
        while let Some(row) = rows.next().map_err(db)? {
            let tag: String = row.get(0).map_err(db)?;
            let started: i64 = row.get(1).map_err(db)?;
            let request: i64 = row.get(2).map_err(db)?;
            let nonce: Vec<u8> = row.get(3).map_err(db)?;
            let ct: Vec<u8> = row.get(4).map_err(db)?;
            let raw = self.unseal(
                &nonce,
                &ct,
                format!("title:{tag}:{started}:{request}").as_bytes(),
            )?;
            titles.insert(
                tag,
                String::from_utf8(raw).map_err(|e| VaultError::Other(e.to_string()))?,
            );
        }
        Ok(titles)
    }

    /// Удаляет записи журнала старше `max_age_secs` (TTL: журнал содержит секреты).
    pub fn purge_journal(&self, max_age_secs: i64) -> Result<usize, VaultError> {
        self.conn
            .execute(
                "DELETE FROM journal WHERE last_seen < ?1",
                params![now() - max_age_secs],
            )
            .map_err(db)
    }

    /// Сохраняет событие прокси (включая данные Request Inspector) в зашифрованную таблицу `traffic_events`
    /// с автоматической ротацией последних `max_keep` записей.
    pub fn save_traffic_event(
        &self,
        id: u64,
        created: u64,
        payload: &[u8],
        max_keep: usize,
    ) -> Result<(), VaultError> {
        let aad = format!("traffic:{id}");
        let (nonce, ct) = self.seal(payload, aad.as_bytes())?;
        self.conn
            .execute(
                "INSERT OR REPLACE INTO traffic_events (id, created, nonce, ct) VALUES (?1, ?2, ?3, ?4)",
                params![id as i64, created as i64, nonce, ct],
            )
            .map_err(db)?;
        if max_keep > 0 {
            self.conn
                .execute(
                    "DELETE FROM traffic_events WHERE id NOT IN (
                        SELECT id FROM traffic_events ORDER BY id DESC LIMIT ?1
                    )",
                    params![max_keep as i64],
                )
                .map_err(db)?;
        }
        Ok(())
    }

    /// Загружает и расшифровывает последние `limit` событий трафика в хронологическом порядке (от старых к новым).
    pub fn load_traffic_events(&self, limit: usize) -> Result<Vec<Vec<u8>>, VaultError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, nonce, ct FROM traffic_events ORDER BY id DESC LIMIT ?1")
            .map_err(db)?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                ))
            })
            .map_err(db)?;
        let mut out = Vec::new();
        for row in rows {
            let (id, nonce, ct) = row.map_err(db)?;
            let aad = format!("traffic:{id}");
            if let Ok(plain) = self.unseal(&nonce, &ct, aad.as_bytes()) {
                out.push(plain);
            }
        }
        out.reverse();
        Ok(out)
    }
}

/// A binary attachment is sealed independently of the inspector's JSON.
pub struct TrafficImage<'a> {
    pub event: u64,
    pub session: &'a str,
    pub attachment: &'a str,
    pub original: bool,
}
impl TrafficImage<'_> {
    fn aad(&self, expires: u64, mime: &str) -> String {
        format!(
            "traffic-image:v1:{}:{}:{}:{}:{expires}:{mime}",
            self.event, self.session, self.attachment, self.original
        )
    }
}

impl SqliteVault {
    pub fn save_traffic_image(
        &self,
        image: TrafficImage<'_>,
        expires: u64,
        mime: &str,
        bytes: &[u8],
    ) -> Result<(), VaultError> {
        let (nonce, ct) = self.seal(bytes, image.aad(expires, mime).as_bytes())?;
        self.conn
            .execute(
                "INSERT INTO traffic_images(event,attachment,original,expires,mime,size,nonce,ct)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    image.event as i64,
                    image.attachment,
                    image.original,
                    expires as i64,
                    mime,
                    ct.len() as i64,
                    nonce,
                    ct
                ],
            )
            .map_err(db)?;
        Ok(())
    }

    pub fn traffic_image(
        &self,
        image: TrafficImage<'_>,
        now_ms: u64,
    ) -> Result<Option<(String, Vec<u8>)>, VaultError> {
        let row = self
            .conn
            .query_row(
                "SELECT expires,mime,nonce,ct FROM traffic_images
             WHERE event=?1 AND attachment=?2 AND original=?3 AND expires>?4",
                params![
                    image.event as i64,
                    image.attachment,
                    image.original,
                    now_ms as i64
                ],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)? as u64,
                        r.get::<_, String>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                        r.get::<_, Vec<u8>>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(db)?;
        row.map(|(expires, mime, nonce, ct)| {
            let bytes = self.unseal(&nonce, &ct, image.aad(expires, &mime).as_bytes())?;
            Ok((mime, bytes))
        })
        .transpose()
    }

    pub fn clean_traffic_images(&self, now_ms: u64, after_restart: bool) -> Result<(), VaultError> {
        self.conn
            .execute(
                "DELETE FROM traffic_images WHERE expires<=?1",
                [now_ms as i64],
            )
            .map_err(db)?;
        if after_restart {
            self.conn
                .execute(
                    "DELETE FROM traffic_images WHERE event NOT IN (SELECT id FROM traffic_events)",
                    [],
                )
                .map_err(db)?;
        }
        const IMAGE_BUDGET: i64 = 128 << 20;
        self.conn
            .execute(
                "DELETE FROM traffic_images WHERE event IN (
                SELECT event FROM (
                    SELECT event, sum(sum(size)) OVER (ORDER BY event DESC) AS used
                    FROM traffic_images GROUP BY event
                ) WHERE used > ?1
            )",
                [IMAGE_BUDGET],
            )
            .map_err(db)?;
        Ok(())
    }
}

impl Vault for SqliteVault {
    fn journal_id(&self, kind: &str, value: &str) -> Result<Option<i64>, VaultError> {
        let blind = self.blind(&["journal", kind, value]);
        self.conn
            .query_row(
                "SELECT id FROM journal WHERE blind=?1",
                params![blind],
                |row| row.get(0),
            )
            .optional()
            .map_err(db)
    }
    fn allocate(&mut self, req: &AllocRequest<'_>) -> Result<TokenId, VaultError> {
        let strategy = format!("{:?}", req.strategy);
        let blind = self.blind(&[
            "entry",
            req.scope.as_str(),
            req.kind,
            req.canonical,
            &strategy,
        ]);
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT ident FROM entries WHERE blind = ?1",
                params![blind],
                |r| r.get(0),
            )
            .optional()
            .map_err(db)?;
        if let Some(i) = existing {
            return parse_ident(&i);
        }
        let mut failure = None;
        let taken = |id: &TokenId| self.taken(req.kind, id).unwrap_or(true);
        let next = || -> u64 {
            let r = self.conn.query_row(
                "INSERT INTO counters (kind, next) VALUES (?1, 1)
                 ON CONFLICT(kind) DO UPDATE SET next = next + 1 RETURNING next",
                params![req.kind],
                |r| r.get::<_, i64>(0),
            );
            match r {
                Ok(n) => n as u64,
                Err(e) => {
                    failure.get_or_insert(e);
                    u64::MAX
                }
            }
        };
        let id = pick_id(req, taken, next);
        if let Some(e) = failure {
            return Err(db(e));
        }
        let payload = serde_json::to_vec(&EntryPayload {
            original: req.original.into(),
            canonical: req.canonical.into(),
        })
        .map_err(|e| VaultError::Other(e.to_string()))?;
        let i = ident(&id);
        let (nonce, ct) = self.seal(&payload, format!("{}:{i}", req.kind).as_bytes())?;
        self.conn
            .execute(
                "INSERT INTO entries (scope, owner, kind, ident, blind, nonce, ct, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![req.scope.as_str(), req.owner, req.kind, i, blind, nonce, ct, now()],
            )
            .map_err(db)?;
        Ok(id)
    }

    fn reserve(&mut self, kind: &str, id: &TokenId) -> Result<(), VaultError> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO reserved (kind, ident) VALUES (?1, ?2)",
                params![kind, ident(id)],
            )
            .map_err(db)?;
        Ok(())
    }

    fn is_reserved(&self, kind: &str, id: &TokenId) -> Result<bool, VaultError> {
        let n: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM reserved WHERE kind = ?1 AND ident = ?2",
                params![kind, ident(id)],
                |r| r.get(0),
            )
            .map_err(db)?;
        Ok(n > 0)
    }

    fn resolve(&self, kind: &str, id: &TokenId) -> Result<Option<Resolved>, VaultError> {
        let i = ident(id);
        let row: Option<(String, String, Vec<u8>, Vec<u8>)> = self
            .conn
            .query_row(
                "SELECT scope, owner, nonce, ct FROM entries WHERE kind = ?1 AND ident = ?2",
                params![kind, i],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(db)?;
        let Some((scope, owner, nonce, ct)) = row else {
            return Ok(None);
        };
        let plain = self.unseal(&nonce, &ct, format!("{kind}:{i}").as_bytes())?;
        let p: EntryPayload =
            serde_json::from_slice(&plain).map_err(|e| VaultError::Other(e.to_string()))?;
        Ok(Some(Resolved {
            original: p.original,
            canonical: p.canonical,
            scope: scope.parse::<Scope>().map_err(VaultError::Other)?,
            owner,
        }))
    }

    fn record(&mut self, e: &JournalEntry) -> Result<(), VaultError> {
        let blind = self.blind(&["journal", &e.kind, &e.value]);
        let payload = serde_json::to_vec(&JournalPayload {
            value: e.value.clone(),
            context: e.context.clone(),
            context_span: e.context_span,
            evidence: e.evidence.clone(),
        })
        .map_err(|err| VaultError::Other(err.to_string()))?;
        let (nonce, ct) = self.seal(&payload, format!("journal:{}", e.kind).as_bytes())?;
        let category = serde_json::to_value(e.category)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        let applied = serde_json::to_value(e.applied)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        let t = now();
        self.conn
            .execute(
                "INSERT INTO journal (id, blind, kind, category, recognizer, shape, probability, applied, first_seen, last_seen, nonce, ct)
                 VALUES ((SELECT last_id+1 FROM journal_sequence WHERE singleton=1), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9, ?10)
                 ON CONFLICT(blind) DO UPDATE SET count = count + 1, last_seen = ?8, probability = ?6,
                    applied = ?7, nonce = ?9, ct = ?10",
                params![blind, e.kind, category, e.recognizer, e.shape, f64::from(e.probability), applied, t, nonce, ct],
            )
            .map_err(db)?;
        Ok(())
    }
}

fn parse_ident(s: &str) -> Result<TokenId, VaultError> {
    let bad = || VaultError::Other(format!("bad ident `{s}`"));
    let (t, v) = s.split_once(':').ok_or_else(bad)?;
    Ok(match t {
        "n" => TokenId::Num(v.parse().map_err(|_| bad())?),
        "h" => TokenId::Hash(v.into()),
        "s" => TokenId::Surrogate(v.into()),
        _ => return Err(bad()),
    })
}

/// Новый случайный мастер-ключ.
pub fn generate_key() -> Result<[u8; 32], VaultError> {
    let mut k = [0u8; 32];
    getrandom::fill(&mut k).map_err(|e| VaultError::Crypto(e.to_string()))?;
    Ok(k)
}

pub fn key_to_hex(k: &[u8; 32]) -> String {
    k.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn key_from_hex(s: &str) -> Result<[u8; 32], VaultError> {
    let s = s.trim();
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(VaultError::Crypto("key must be 64 hex chars".into()));
    }
    let mut k = [0u8; 32];
    for (i, b) in k.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)
            .map_err(|_| VaultError::Crypto("key must be hex".into()))?;
    }
    Ok(k)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaponir_core::Strategy;

    #[test]
    fn session_titles_follow_the_latest_request_and_session_retention() {
        let vault = SqliteVault::open_in_memory(&[5; 32]).unwrap();
        vault
            .save_session_title("a", 101, 7, "Новое название")
            .unwrap();
        vault
            .save_session_title("a", 100, 6, "Старое название")
            .unwrap();
        vault
            .save_session_title("b", 102, 8, "Другая сессия")
            .unwrap();
        let visible = vault.session_titles(&["a", "a", "unknown"]).unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible["a"], "Новое название");
        vault.purge_sessions(0).unwrap();
        assert!(vault.session_titles(&["a", "b"]).unwrap().is_empty());
    }

    #[test]
    fn immediate_transaction_commits_or_rolls_back_every_record() {
        let v = SqliteVault::open_in_memory(&[5; 32]).unwrap();
        let change = |value: &[u8], fail: bool| -> Result<(), VaultError> {
            v.transaction(|| {
                v.put_app_record("test", "txn", value)?;
                v.set_private_setting("txn", value)?;
                if fail {
                    return Err(VaultError::Other("stop".into()));
                }
                Ok(())
            })
        };
        change(b"before", false).unwrap();
        assert!(change(b"discard", true).is_err());
        assert_eq!(v.private_setting("txn").unwrap().unwrap(), b"before");
        assert_eq!(v.app_record("test").unwrap().unwrap(), b"before");
        change(b"after", false).unwrap();
        assert_eq!(v.app_record("test").unwrap().unwrap(), b"after");
    }

    #[test]
    fn background_records_are_encrypted_and_bound_to_id_and_state() {
        let v = SqliteVault::open_in_memory(&[71; 32]).unwrap();
        let text = b"BackgroundPrivateSource_482";
        v.put_app_record("job-a", "queued", text).unwrap();
        assert_eq!(v.app_record("job-a").unwrap().unwrap(), text);
        let raw: Vec<u8> = v
            .conn
            .query_row("SELECT ct FROM app_records WHERE id='job-a'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(!raw.windows(text.len()).any(|w| w == text));
        v.conn
            .execute("UPDATE app_records SET kind='running' WHERE id='job-a'", [])
            .unwrap();
        assert!(v.app_record("job-a").is_err());
        v.put_app_record("job-a", "running", text).unwrap();
        v.conn
            .execute("UPDATE app_records SET id='job-b' WHERE id='job-a'", [])
            .unwrap();
        assert!(v.app_record("job-b").is_err());
    }

    fn req<'a>(canonical: &'a str, strategy: Strategy, hash: &'a str) -> AllocRequest<'a> {
        AllocRequest {
            scope: Scope::Personal,
            owner: "me",
            kind: "SVC",
            canonical,
            original: canonical,
            strategy,
            hash_hex: hash,
            surrogate: None,
        }
    }

    #[test]
    fn private_settings_are_encrypted_persistent_and_bound_to_name() {
        let path = std::env::temp_dir().join(format!(
            "kaponir-setting-{}.sqlite",
            key_to_hex(&generate_key().unwrap())
        ));
        let key = [17; 32];
        let secret = b"provider-key-never-plaintext";
        {
            let v = SqliteVault::open(&path, &key).unwrap();
            v.set_private_setting("provider:openai", secret).unwrap();
            let raw: Vec<u8> = v
                .conn
                .query_row(
                    "SELECT value FROM meta WHERE key='private:provider:openai'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!raw.windows(secret.len()).any(|w| w == secret));
            v.conn
                .execute(
                    "INSERT INTO meta (key,value) VALUES ('private:provider:anthropic',?1)",
                    [raw],
                )
                .unwrap();
            assert!(v.private_setting("provider:anthropic").is_err());
        }
        let v = SqliteVault::open(&path, &key).unwrap();
        assert_eq!(
            v.private_setting("provider:openai").unwrap().as_deref(),
            Some(secret.as_slice())
        );
        assert!(v.private_setting("missing").unwrap().is_none());
        v.set_private_setting("provider:openai", b"replacement")
            .unwrap();
        assert_eq!(
            v.private_setting("provider:openai").unwrap().unwrap(),
            b"replacement"
        );
        v.delete_private_setting("provider:openai").unwrap();
        assert!(v.private_setting("provider:openai").unwrap().is_none());
        drop(v);
        let bytes = std::fs::read(&path).unwrap();
        assert!(!bytes.windows(secret.len()).any(|w| w == secret));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn allocate_resolve_reserve() {
        let mut v = SqliteVault::open_in_memory(&[1; 32]).unwrap();
        v.reserve("SVC", &TokenId::Num(1)).unwrap();
        let a = v.allocate(&req("billing", Strategy::Variable, "")).unwrap();
        assert_eq!(a, TokenId::Num(2));
        assert_eq!(
            v.allocate(&req("billing", Strategy::Variable, "")).unwrap(),
            a
        );
        assert_eq!(
            v.allocate(&req("auth", Strategy::Variable, "")).unwrap(),
            TokenId::Num(3)
        );
        let h1 = v.allocate(&req("x", Strategy::Hmac, "8f2a1c99aa")).unwrap();
        let h2 = v.allocate(&req("y", Strategy::Hmac, "8f2a1c77bb")).unwrap();
        assert_eq!(h1, TokenId::Hash("8f2a1c".into()));
        assert_eq!(h2, TokenId::Hash("8f2a1c7".into()));
        assert_eq!(v.resolve("SVC", &a).unwrap().unwrap().original, "billing");
        assert!(v.resolve("SVC", &TokenId::Num(1)).unwrap().is_none());
        assert!(v.is_reserved("SVC", &TokenId::Num(1)).unwrap());
    }

    #[test]
    fn wrong_key_rejected() {
        let dir = std::env::temp_dir().join(format!("kaponir-vault-test-{}", std::process::id()));
        let path = dir.join("v.db");
        let _ = std::fs::remove_dir_all(&dir);
        {
            let mut v = SqliteVault::open(&path, &[1; 32]).unwrap();
            v.allocate(&req("billing", Strategy::Variable, "")).unwrap();
        }
        assert!(SqliteVault::open(&path, &[2; 32]).is_err());
        let v = SqliteVault::open(&path, &[1; 32]).unwrap();
        assert_eq!(
            v.resolve("SVC", &TokenId::Num(1))
                .unwrap()
                .unwrap()
                .original,
            "billing"
        );
        let raw = std::fs::read(&path).unwrap();
        assert!(
            !raw.windows(7).any(|w| w == b"billing"),
            "plaintext leaked into vault file"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accepted_records_only_are_opened_and_authenticated() {
        let v = SqliteVault::open_in_memory(&[9; 32]).unwrap();
        v.put_app_record("old", "decision", b"old").unwrap();
        v.put_app_record("wanted", "decision", b"current").unwrap();
        v.put_app_record("else", "proposal", b"other").unwrap();
        v.conn
            .execute("UPDATE app_records SET ct=x'00' WHERE id='old'", [])
            .unwrap();
        let chosen = v
            .app_records_matching("decision", |id| id != "old")
            .unwrap();
        assert_eq!(chosen, [("wanted".to_owned(), b"current".to_vec())]);
        assert!(
            v.app_records_matching("decision", |id| id == "old")
                .is_err()
        );
        assert!(v.app_records("decision", 2).is_err());
        assert_eq!(v.app_records_recent("decision", 1).unwrap(), chosen);
    }

    #[test]
    fn encrypted_pages_do_not_skip_rows_after_kind_changes() {
        let v = SqliteVault::open_in_memory(&[17; 32]).unwrap();
        let mut inserted = 0;
        for total in [1_000, 10_000, 100_000] {
            v.transaction(|| -> Result<(), VaultError> {
                for id in inserted..total {
                    v.put_app_record(&format!("row:{id}"), "active", b"fixture")?;
                }
                Ok(())
            })
            .unwrap();
            let started = std::time::Instant::now();
            let mut cursor = 0;
            let mut seen = 0;
            loop {
                let page = v.app_records_page("active", &mut cursor, 256).unwrap();
                if page.is_empty() {
                    break;
                }
                assert!(page.len() <= 256);
                if total == 100_000 {
                    v.put_app_record(&page[0].0, "retired", b"fixture").unwrap();
                }
                for (id, value) in page {
                    assert_eq!(id, format!("row:{seen}"));
                    assert_eq!(value, b"fixture");
                    seen += 1;
                }
            }
            assert_eq!(seen, total);
            eprintln!("{total} encrypted records in {:?}", started.elapsed());
            inserted = total;
        }
    }

    #[test]
    fn journal_roundtrip() {
        let mut v = SqliteVault::open_in_memory(&[3; 32]).unwrap();
        let e = JournalEntry {
            kind: "PROJ".into(),
            category: kaponir_core::Category::Infra,
            recognizer: "paths".into(),
            value: "zorg".into(),
            shape: "x".into(),
            context: "/srv/zorg/app".into(),
            context_span: Some([5, 9]),
            probability: 0.6,
            applied: kaponir_core::Verdict::Mask,
            evidence: vec![],
        };
        v.record(&e).unwrap();
        v.record(&e).unwrap();
        let rows = v.journal(Some("open"), 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].count, 2);
        assert_eq!(rows[0].value, "zorg");
        assert_eq!(rows[0].context_span, Some([5, 9]));
        let id = rows[0].id;
        assert!(!v.has_journal_rechecks().unwrap());
        for status in ["masked", "kept"] {
            v.set_journal_status(id, status).unwrap();
            v.record(&e).unwrap();
            let first = v.journal_rechecks(0, 256).unwrap();
            assert_eq!(first.len(), 1);
            v.record(&e).unwrap();
            v.finish_journal_rechecks(&first).unwrap();
            let newer = v.journal_rechecks(0, 256).unwrap();
            assert_eq!(newer.len(), 1);
            assert_ne!(first, newer);
            v.finish_journal_rechecks(&newer).unwrap();
            assert!(!v.has_journal_rechecks().unwrap());
        }
        v.record(&e).unwrap();
        assert!(v.set_journal_status(rows[0].id, "resolved").unwrap());
        assert!(!v.has_journal_rechecks().unwrap());
        assert!(v.journal(Some("open"), 10).unwrap().is_empty());
    }

    #[test]
    fn purge_does_not_recycle_numbers_or_retain_rollback_rights() {
        let mut v = SqliteVault::open_in_memory(&[3; 32]).unwrap();
        let mut e = JournalEntry {
            kind: "PROJ".into(),
            category: kaponir_core::Category::Infra,
            recognizer: "fixture".into(),
            value: "old".into(),
            shape: "x".into(),
            context: String::new(),
            context_span: None,
            probability: 0.6,
            applied: kaponir_core::Verdict::Mask,
            evidence: vec![],
        };
        v.record(&e).unwrap();
        let old = v.journal_id("PROJ", "old").unwrap().unwrap();
        v.queue_finding_review(&format!("detector:{old}")).unwrap();
        let key = format!("review-owner:detector:{old}:team");
        v.put_app_record(&key, "review-owner", b"[]").unwrap();
        v.conn
            .execute("UPDATE journal SET last_seen=0", [])
            .unwrap();
        assert_eq!(v.purge_journal(30 * 86400).unwrap(), 1);
        assert!(v.app_record(&key).unwrap().is_none());
        assert!(v.pending_finding_reviews(5).unwrap().is_empty());
        e.value = "new".into();
        v.record(&e).unwrap();
        assert!(v.journal_id("PROJ", "new").unwrap().unwrap() > old);
        // Simulate an upgrade with a higher, already purged ID in the old vault.
        v.put_app_record("review-decision:detector:92", "review-decision", b"{}")
            .unwrap();
        v.conn.execute("DELETE FROM journal_sequence", []).unwrap();
        v.conn.execute_batch(SCHEMA).unwrap();
        e.value = "upgraded".into();
        v.record(&e).unwrap();
        assert_eq!(v.journal_id("PROJ", "upgraded").unwrap(), Some(93));
    }

    #[test]
    fn deferring_detector_review_keeps_journal_and_document_queue() {
        let mut v = SqliteVault::open_in_memory(&[3; 32]).unwrap();
        v.set_automatic_finding_review(true).unwrap();
        v.set_queue_detector_findings(false).unwrap();
        let mut entry = JournalEntry {
            kind: "PROJ".into(),
            category: kaponir_core::Category::Infra,
            recognizer: "paths".into(),
            value: "deferred".into(),
            shape: "x".into(),
            context: "deferred".into(),
            context_span: Some([0, 8]),
            probability: 0.6,
            applied: kaponir_core::Verdict::Mask,
            evidence: vec![],
        };
        v.record(&entry).unwrap();
        assert!(v.journal_id(&entry.kind, &entry.value).unwrap().is_some());
        assert!(v.pending_finding_reviews(10).unwrap().is_empty());
        v.queue_finding_review("learning:document").unwrap();
        v.set_queue_detector_findings(true).unwrap();
        entry.value = "immediate".into();
        entry.context = entry.value.clone();
        entry.context_span = Some([0, entry.value.len()]);
        v.record(&entry).unwrap();
        let id = v.journal_id(&entry.kind, &entry.value).unwrap().unwrap();
        assert_eq!(
            v.pending_finding_reviews(10).unwrap(),
            ["learning:document".to_owned(), format!("detector:{id}")]
        );
    }

    #[test]
    fn session_roundtrip() {
        let v = SqliteVault::open_in_memory(&[4; 32]).unwrap();
        assert!(v.load_session("s1").unwrap().is_empty());
        let k = Known {
            text: "zorg".into(),
            kind: "PROJ".into(),
            canonical: "zorg".into(),
            scope: Scope::Personal,
            strategy: Strategy::Variable,
            form: kaponir_core::TokenForm::Snake,
        };
        v.save_session("s1", std::slice::from_ref(&k)).unwrap();
        v.save_session("s1", &[k.clone(), k.clone()]).unwrap();
        assert_eq!(v.load_session("s1").unwrap(), vec![k.clone(), k.clone()]);
        assert!(v.load_session("s2").unwrap().is_empty());
        let mut keep = k.clone();
        keep.kind = "CUSTOM".into();
        v.save_session("s2", &[k, keep.clone()]).unwrap();
        v.begin().unwrap();
        v.forget_session_values(|value| value.kind == "PROJ" && value.text == "zorg")
            .unwrap();
        v.commit().unwrap();
        assert!(v.load_session("s1").unwrap().is_empty());
        assert_eq!(v.load_session("s2").unwrap(), vec![keep]);
        assert_eq!(v.purge_sessions(-10).unwrap(), 2);
    }
}
