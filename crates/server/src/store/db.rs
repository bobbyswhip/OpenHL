//! Portable SQL for the store (docs/design/shared-store.md): every statement is written once and runs on
//! SQLite (rusqlite, the self-hosted default) or Postgres (the `postgres` crate, the shared realm store).
//!
//! - The API mirrors the rusqlite calls the store was written with: [`execute`](Db::execute),
//!   [`query_row`](Db::query_row) (+ [`OptionalExtension::optional`]), [`prepare`](Db::prepare) /
//!   [`Stmt::query_map`], [`transaction`](Db::transaction) (rolled back when dropped uncommitted) and a
//!   [`params!`](crate::params) macro of [`Val`]s.
//! - SQL is the common dialect: `?N` placeholders (rewritten to `$N` for Postgres), `ON CONFLICT (...)`
//!   upserts with a target, `RETURNING id` instead of `last_insert_rowid()`, no SQLite-only functions.
//!   Tables a query orders by `rowid` carry a real `rowid` identity column on Postgres.
//! - Values travel as [`Val`] (NULL, 64-bit integer, double, text, bytes); on Postgres each is encoded for
//!   the type the server inferred for its placeholder, and every integer, float, text, bytea, bool and
//!   integral NUMERIC (a `SUM`) column decodes back to a [`Val`].

use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::HashMap,
    fmt,
};

use anyhow::{Context, Result, anyhow, bail};

/// One SQL value.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Null,
    I(i64),
    F(f64),
    T(String),
    B(Vec<u8>),
}

macro_rules! from_int {
    ($($t:ty),*) => {$(impl From<$t> for Val { fn from(v: $t) -> Self { Val::I(v as i64) } })*};
}
from_int!(i64, i32, i16, i8, u32, u16, u8, u64, usize, isize);

impl From<bool> for Val {
    fn from(v: bool) -> Self {
        Val::I(v as i64)
    }
}
impl From<f64> for Val {
    fn from(v: f64) -> Self {
        Val::F(v)
    }
}
impl From<f32> for Val {
    fn from(v: f32) -> Self {
        Val::F(v as f64)
    }
}
impl From<&str> for Val {
    fn from(v: &str) -> Self {
        Val::T(v.to_owned())
    }
}
impl From<String> for Val {
    fn from(v: String) -> Self {
        Val::T(v)
    }
}
impl From<Cow<'_, str>> for Val {
    fn from(v: Cow<'_, str>) -> Self {
        Val::T(v.into_owned())
    }
}
impl From<&[u8]> for Val {
    fn from(v: &[u8]) -> Self {
        Val::B(v.to_vec())
    }
}
impl From<Vec<u8>> for Val {
    fn from(v: Vec<u8>) -> Self {
        Val::B(v)
    }
}
impl<T: Into<Val>> From<Option<T>> for Val {
    fn from(v: Option<T>) -> Self {
        v.map_or(Val::Null, Into::into)
    }
}
impl<T: Clone + Into<Val>> From<&T> for Val {
    fn from(v: &T) -> Self {
        v.clone().into()
    }
}

/// Statement parameters: `params![a, b]`, `[a]`, or a `Vec<Val>`.
pub trait Params {
    fn vals(self) -> Vec<Val>;
}
impl<T: Into<Val>, const N: usize> Params for [T; N] {
    fn vals(self) -> Vec<Val> {
        self.into_iter().map(Into::into).collect()
    }
}
impl Params for Vec<Val> {
    fn vals(self) -> Vec<Val> {
        self
    }
}
impl Params for &[Val] {
    fn vals(self) -> Vec<Val> {
        self.to_vec()
    }
}

/// `params![a, b, ...]`: a statement's parameters (any `Into<Val>`).
#[macro_export]
macro_rules! params {
    ($($x:expr),* $(,)?) => {{
        let v: Vec<$crate::store::db::Val> = vec![$($crate::store::db::Val::from(&$x)),*];
        v
    }};
}
/// A value read back as a Rust type (`Row::get`).
pub trait FromVal: Sized {
    fn from_val(v: &Val) -> Result<Self>;
}

fn int(v: &Val) -> Result<i64> {
    match v {
        Val::I(i) => Ok(*i),
        other => bail!("expected an integer, got {other:?}"),
    }
}

macro_rules! from_val_int {
    ($($t:ty),*) => {$(impl FromVal for $t {
        fn from_val(v: &Val) -> Result<Self> {
            let i = int(v)?;
            <$t>::try_from(i).map_err(|_| anyhow!("integer {i} out of range for {}", stringify!($t)))
        }
    })*};
}
from_val_int!(i32, i16, u32, u16, u8, u64, usize);

impl FromVal for i64 {
    fn from_val(v: &Val) -> Result<Self> {
        int(v)
    }
}
impl FromVal for bool {
    fn from_val(v: &Val) -> Result<Self> {
        Ok(int(v)? != 0)
    }
}
impl FromVal for f64 {
    fn from_val(v: &Val) -> Result<Self> {
        match v {
            Val::F(f) => Ok(*f),
            Val::I(i) => Ok(*i as f64),
            other => bail!("expected a number, got {other:?}"),
        }
    }
}
impl FromVal for f32 {
    fn from_val(v: &Val) -> Result<Self> {
        Ok(f64::from_val(v)? as f32)
    }
}
impl FromVal for String {
    fn from_val(v: &Val) -> Result<Self> {
        match v {
            Val::T(s) => Ok(s.clone()),
            other => bail!("expected text, got {other:?}"),
        }
    }
}
impl FromVal for Vec<u8> {
    fn from_val(v: &Val) -> Result<Self> {
        match v {
            Val::B(b) => Ok(b.clone()),
            Val::T(s) => Ok(s.as_bytes().to_vec()),
            other => bail!("expected bytes, got {other:?}"),
        }
    }
}
impl<T: FromVal> FromVal for Option<T> {
    fn from_val(v: &Val) -> Result<Self> {
        match v {
            Val::Null => Ok(None),
            v => T::from_val(v).map(Some),
        }
    }
}
impl FromVal for Val {
    fn from_val(v: &Val) -> Result<Self> {
        Ok(v.clone())
    }
}

/// A column index (rusqlite's `get::<_, T>(i)` shape).
pub trait RowIndex {
    fn idx(self) -> usize;
}
impl RowIndex for usize {
    fn idx(self) -> usize {
        self
    }
}

/// One result row.
#[derive(Clone, Debug, PartialEq)]
pub struct Row(pub Vec<Val>);

impl Row {
    pub fn get<I: RowIndex, T: FromVal>(&self, i: I) -> Result<T> {
        let i = i.idx();
        let v = self.0.get(i).ok_or_else(|| anyhow!("no column {i} (row has {})", self.0.len()))?;
        T::from_val(v).with_context(|| format!("column {i}"))
    }
}

/// `query_row` found nothing (`.optional()` turns it into `None`).
#[derive(Debug)]
pub struct NoRows;
impl fmt::Display for NoRows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("query returned no rows")
    }
}
impl std::error::Error for NoRows {}

pub trait OptionalExtension<T> {
    fn optional(self) -> Result<Option<T>>;
}
impl<T> OptionalExtension<T> for Result<T> {
    fn optional(self) -> Result<Option<T>> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.downcast_ref::<NoRows>().is_some() => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// Which database a [`Db`] talks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Sqlite,
    Postgres,
}

/// A database connection: the backend part (each backend implements these; [`DbExt`] adds the API).
pub trait Db {
    fn kind(&self) -> Kind;
    /// This connection as a trait object (statements and transactions borrow it).
    fn as_dyn(&self) -> &dyn Db;
    fn exec_vals(&self, sql: &str, p: &[Val]) -> Result<usize>;
    fn rows_vals(&self, sql: &str, p: &[Val]) -> Result<Vec<Row>>;
    /// Several statements without parameters.
    fn batch(&self, sql: &str) -> Result<()>;
    /// The SQLite connection (backups, integrity checks, pragmas); `None` on Postgres.
    fn sqlite(&self) -> Option<&rusqlite::Connection> {
        None
    }
    /// Shared store phase 3: the realm this connection speaks for (`""`: a store of one realm).
    fn realm(&self) -> &str {
        ""
    }
    /// Sets [`Db::realm`] (a shared store at open; tests with several realms).
    fn set_realm(&mut self, _realm: &str) -> Result<()> {
        Ok(())
    }
    /// Phase 6a: the connection is gone (the server went away or the network dropped); a local file never is.
    fn lost(&self) -> bool {
        false
    }
    /// Phase 6a: a statement failed because the connection went away (since the last reconnect): the work in
    /// hand didn't land (or, for a cut-off COMMIT, [`Db::in_doubt`] tells).
    fn dropped(&self) -> bool {
        false
    }
    /// Phase 6a: a fresh connection in place of a lost one (TLS again, statements prepared again on first
    /// use, the session's realm set again).
    fn reconnect(&mut self) -> Result<()> {
        Ok(())
    }
    /// Phase 6a, after a reconnect: did the transaction whose COMMIT the drop cut off land? `None`: nothing
    /// was in doubt. Asking clears it.
    fn in_doubt(&mut self) -> Result<Option<bool>> {
        Ok(None)
    }
    /// Phase 6a: the account leases this connection holds (`store::realm::LeaseBook`; the writer's).
    fn leases(&self) -> Option<&super::realm::LeaseBook> {
        None
    }
}

/// The store's SQL API over any [`Db`] (rusqlite's call shapes).
pub trait DbExt: Db {
    fn execute(&self, sql: &str, p: impl Params) -> Result<usize> {
        self.exec_vals(sql, &p.vals())
    }

    fn execute_batch(&self, sql: &str) -> Result<()> {
        self.batch(sql)
    }

    /// The first row through `f`; [`NoRows`] when there is none.
    fn query_row<T>(&self, sql: &str, p: impl Params, f: impl FnOnce(&Row) -> Result<T>) -> Result<T> {
        let rows = self.rows_vals(sql, &p.vals())?;
        f(rows.first().ok_or(NoRows)?)
    }

    fn prepare(&self, sql: &str) -> Result<Stmt<'_>> {
        Ok(Stmt { db: self.as_dyn(), sql: sql.to_owned() })
    }

    /// Begins a transaction; it rolls back when dropped without [`Tx::commit`].
    fn transaction(&mut self) -> Result<Tx<'_>> {
        self.batch("BEGIN")?;
        Ok(Tx { db: self.as_dyn(), done: false })
    }
}

impl<T: Db + ?Sized> DbExt for T {}

impl<T: Db + ?Sized> Db for Box<T> {
    fn kind(&self) -> Kind {
        (**self).kind()
    }
    fn as_dyn(&self) -> &dyn Db {
        (**self).as_dyn()
    }
    fn exec_vals(&self, sql: &str, p: &[Val]) -> Result<usize> {
        (**self).exec_vals(sql, p)
    }
    fn rows_vals(&self, sql: &str, p: &[Val]) -> Result<Vec<Row>> {
        (**self).rows_vals(sql, p)
    }
    fn batch(&self, sql: &str) -> Result<()> {
        (**self).batch(sql)
    }
    fn sqlite(&self) -> Option<&rusqlite::Connection> {
        (**self).sqlite()
    }
    fn realm(&self) -> &str {
        (**self).realm()
    }
    fn set_realm(&mut self, realm: &str) -> Result<()> {
        (**self).set_realm(realm)
    }
    fn lost(&self) -> bool {
        (**self).lost()
    }
    fn dropped(&self) -> bool {
        (**self).dropped()
    }
    fn reconnect(&mut self) -> Result<()> {
        (**self).reconnect()
    }
    fn in_doubt(&mut self) -> Result<Option<bool>> {
        (**self).in_doubt()
    }
    fn leases(&self) -> Option<&super::realm::LeaseBook> {
        (**self).leases()
    }
}

/// A statement (prepared and cached by the backend on first use).
pub struct Stmt<'s> {
    db: &'s dyn Db,
    sql: String,
}

impl Stmt<'_> {
    pub fn execute(&mut self, p: impl Params) -> Result<usize> {
        self.db.exec_vals(&self.sql, &p.vals())
    }

    /// Every row through `f` (rusqlite's shape: an iterator of results).
    pub fn query_map<T>(&mut self, p: impl Params, mut f: impl FnMut(&Row) -> Result<T>) -> Result<std::vec::IntoIter<Result<T>>> {
        let rows = self.db.rows_vals(&self.sql, &p.vals())?;
        Ok(rows.iter().map(&mut f).collect::<Vec<_>>().into_iter())
    }

}

/// An open transaction (a [`Db`] itself).
pub struct Tx<'t> {
    db: &'t dyn Db,
    done: bool,
}

impl Tx<'_> {
    pub fn commit(mut self) -> Result<()> {
        self.done = true;
        self.db.batch("COMMIT")
    }
}

impl Db for Tx<'_> {
    fn kind(&self) -> Kind {
        self.db.kind()
    }
    fn as_dyn(&self) -> &dyn Db {
        self.db
    }
    fn exec_vals(&self, sql: &str, p: &[Val]) -> Result<usize> {
        self.db.exec_vals(sql, p)
    }
    fn rows_vals(&self, sql: &str, p: &[Val]) -> Result<Vec<Row>> {
        self.db.rows_vals(sql, p)
    }
    fn batch(&self, sql: &str) -> Result<()> {
        self.db.batch(sql)
    }
    fn sqlite(&self) -> Option<&rusqlite::Connection> {
        self.db.sqlite()
    }
    fn realm(&self) -> &str {
        self.db.realm()
    }
    fn lost(&self) -> bool {
        self.db.lost()
    }
    fn dropped(&self) -> bool {
        self.db.dropped()
    }
    fn leases(&self) -> Option<&super::realm::LeaseBook> {
        self.db.leases()
    }
}

impl Drop for Tx<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.db.batch("ROLLBACK");
        }
    }
}

/// Shared store phase 3: serialises read-modify-write transactions on `key` across realms. Postgres: a
/// transaction-scoped advisory lock (held until commit or rollback); SQLite: nothing (one writer already).
pub fn lock_key(tx: &dyn Db, key: &str) -> Result<()> {
    if tx.kind() == Kind::Postgres {
        tx.exec_vals("SELECT pg_advisory_xact_lock(hashtextextended(?1, 0))", &[Val::T(key.to_owned())])?;
    }
    Ok(())
}

/// A unique / primary key violation (a name taken), on either backend.
pub fn is_unique_violation(e: &anyhow::Error) -> bool {
    if let Some(rusqlite::Error::SqliteFailure(f, _)) = e.downcast_ref::<rusqlite::Error>() {
        return f.code == rusqlite::ErrorCode::ConstraintViolation;
    }
    if let Some(pg) = e.downcast_ref::<postgres::Error>() {
        return pg.code() == Some(&postgres::error::SqlState::UNIQUE_VIOLATION);
    }
    false
}

// ---------------------------------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------------------------------

/// [`Db`] over a rusqlite connection (and its realm: `""` unless a test sets one; and its leases).
pub struct SqliteDb(pub rusqlite::Connection, pub String, pub super::realm::LeaseBook);

impl SqliteDb {
    pub fn new(conn: rusqlite::Connection) -> Self {
        SqliteDb(conn, String::new(), Default::default())
    }
}

impl rusqlite::ToSql for Val {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        use rusqlite::types::{ToSqlOutput, ValueRef};
        Ok(ToSqlOutput::Borrowed(match self {
            Val::Null => ValueRef::Null,
            Val::I(i) => ValueRef::Integer(*i),
            Val::F(f) => ValueRef::Real(*f),
            Val::T(s) => ValueRef::Text(s.as_bytes()),
            Val::B(b) => ValueRef::Blob(b),
        }))
    }
}

fn from_sqlite(v: rusqlite::types::ValueRef<'_>) -> Val {
    use rusqlite::types::ValueRef;
    match v {
        ValueRef::Null => Val::Null,
        ValueRef::Integer(i) => Val::I(i),
        ValueRef::Real(f) => Val::F(f),
        ValueRef::Text(t) => Val::T(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Val::B(b.to_vec()),
    }
}

impl Db for SqliteDb {
    fn kind(&self) -> Kind {
        Kind::Sqlite
    }

    fn as_dyn(&self) -> &dyn Db {
        self
    }

    fn exec_vals(&self, sql: &str, p: &[Val]) -> Result<usize> {
        let mut st = self.0.prepare_cached(sql)?;
        Ok(st.execute(rusqlite::params_from_iter(p.iter()))?)
    }

    fn rows_vals(&self, sql: &str, p: &[Val]) -> Result<Vec<Row>> {
        let mut st = self.0.prepare_cached(sql)?;
        let n = st.column_count();
        let mut rows = st.query(rusqlite::params_from_iter(p.iter()))?;
        let mut out = vec![];
        while let Some(r) = rows.next()? {
            out.push(Row((0..n).map(|i| r.get_ref(i).map(from_sqlite)).collect::<rusqlite::Result<Vec<_>>>()?));
        }
        Ok(out)
    }

    fn batch(&self, sql: &str) -> Result<()> {
        Ok(self.0.execute_batch(sql)?)
    }

    fn sqlite(&self) -> Option<&rusqlite::Connection> {
        Some(&self.0)
    }

    fn realm(&self) -> &str {
        &self.1
    }

    fn set_realm(&mut self, realm: &str) -> Result<()> {
        self.1 = realm.to_owned();
        Ok(())
    }

    fn leases(&self) -> Option<&super::realm::LeaseBook> {
        Some(&self.2)
    }
}

// ---------------------------------------------------------------------------------------------------
// Postgres
// ---------------------------------------------------------------------------------------------------

/// [`Db`] over a synchronous Postgres client, with a per-connection prepared-statement cache.
pub struct PgDb {
    client: RefCell<postgres::Client>,
    stmts: RefCell<HashMap<String, postgres::Statement>>,
    /// Shared store phase 3: the realm this connection speaks for (also `openhl.realm` on the session,
    /// which the audit log's `realm` column defaults to).
    realm: String,
    /// Phase 6a: what [`Db::reconnect`] connects with again.
    cfg: postgres::Config,
    tls: Option<rustls::ClientConfig>,
    /// A statement failed the way a dropped connection does (the client may not have noticed yet).
    broken: Cell<bool>,
    /// The transaction id of a COMMIT the drop cut off (`txid_status` answers after the reconnect).
    doubt: Cell<Option<i64>>,
    leases: super::realm::LeaseBook,
    /// The session's `SET search_path` (a test schema), set again on a new connection.
    path: RefCell<Option<String>>,
}

/// Phase 6a: does this error mean the database can't be reached (worth waiting for), rather than a refusal
/// (bad password, a certificate that doesn't verify, a broken statement)? A connection that closed, an
/// I/O error, a connect timeout, the server shutting down or starting up, or too many connections.
pub fn unreachable(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<postgres::Error>().is_some_and(pg_unreachable))
}

fn pg_unreachable(e: &postgres::Error) -> bool {
    if e.is_closed() {
        return true;
    }
    if let Some(code) = e.code() {
        let c = code.code();
        return c.starts_with("08") || matches!(c, "57P01" | "57P02" | "57P03" | "53300");
    }
    // The error kinds aren't public; their messages are (tokio-postgres `Kind`): I/O, connect, timeout, and a
    // TLS handshake that failed for a reason other than the certificate (a reset mid-handshake).
    let msg = e.to_string();
    let deep = format!("{e:?}").to_ascii_lowercase();
    match msg.as_str() {
        "error communicating with the server" | "error connecting to server" | "timeout waiting for server" => true,
        "error performing TLS handshake" => !deep.contains("certificate"),
        _ => false,
    }
}

impl PgDb {
    /// Connects to `url`. `OPENHL_PG_PASSWORD`, when set, supplies the password (so it needn't be in the URL);
    /// `OPENHL_PG_CA` names the CA bundle (PEM) the server's certificate must chain to (see [`Self::connect_with`]).
    pub fn connect(url: &str) -> Result<Self> {
        let ca = std::env::var_os("OPENHL_PG_CA").filter(|p| !p.is_empty()).map(std::path::PathBuf::from);
        Self::connect_with(url, ca.as_deref())
    }

    /// Connects to `url`, with TLS when `ca` is given or the URL's `sslmode` asks for it:
    /// - `sslmode=disable`: no TLS;
    /// - `sslmode=require` / `verify-ca` / `verify-full`: TLS, the server's certificate verified against `ca`
    ///   (its chain *and* the URL's host name: stricter than libpq's `require`); refused without a `ca`;
    /// - no `sslmode` (or `prefer`): TLS verified against `ca` when one is given, else plain (local development).
    pub fn connect_with(url: &str, ca: Option<&std::path::Path>) -> Result<Self> {
        let (bare, mode) = take_sslmode(url)?;
        let mut cfg: postgres::Config = bare.parse().with_context(|| format!("parsing {}", redact(url)))?;
        if let Some(pw) = std::env::var("OPENHL_PG_PASSWORD").ok().filter(|p| !p.is_empty()) {
            cfg.password(pw);
        }
        let tls = match (mode.as_deref(), ca) {
            (Some("disable"), _) => false,
            (Some(m @ ("require" | "verify-ca" | "verify-full")), None) => bail!("sslmode={m} needs the server's CA bundle: set OPENHL_PG_CA to its PEM file"),
            (Some("require" | "verify-ca" | "verify-full"), Some(_)) | (None | Some("prefer"), Some(_)) => true,
            (None | Some("prefer"), None) => false,
            (Some(other), _) => bail!("sslmode={other} isn't supported (disable, prefer, require, verify-ca, verify-full)"),
        };
        // Phase 6a: a dead network must show up as an error in seconds, not after the OS's TCP timeout (minutes):
        // a bounded connect, TCP keepalives, and (Linux) a bound on unacknowledged sends. The URL's own wins.
        if cfg.get_connect_timeout().is_none() {
            cfg.connect_timeout(std::time::Duration::from_secs(5));
        }
        cfg.keepalives(true).keepalives_idle(std::time::Duration::from_secs(10)).keepalives_interval(std::time::Duration::from_secs(5)).keepalives_retries(3);
        if cfg.get_tcp_user_timeout().is_none() {
            cfg.tcp_user_timeout(std::time::Duration::from_secs(30));
        }
        let tls = match ca.filter(|_| tls) {
            Some(ca) => {
                cfg.ssl_mode(postgres::config::SslMode::Require);
                Some(tls_config(ca)?)
            }
            None => {
                cfg.ssl_mode(postgres::config::SslMode::Disable);
                None
            }
        };
        let client = open(&cfg, tls.as_ref()).with_context(|| format!("connecting to {}{}", redact(url), if tls.is_some() { " (TLS)" } else { "" }))?;
        Ok(PgDb {
            client: RefCell::new(client),
            stmts: RefCell::new(HashMap::new()),
            realm: String::new(),
            cfg,
            tls,
            broken: Cell::new(false),
            doubt: Cell::new(None),
            leases: Default::default(),
            path: RefCell::new(None),
        })
    }

    /// Remembers a failure that means the connection is gone.
    fn note<T>(&self, r: std::result::Result<T, postgres::Error>) -> std::result::Result<T, postgres::Error> {
        if let Err(e) = &r
            && pg_unreachable(e)
        {
            self.broken.set(true);
        }
        r
    }

    fn stmt(&self, sql: &str) -> Result<postgres::Statement> {
        if let Some(s) = self.stmts.borrow().get(sql) {
            return Ok(s.clone());
        }
        let pg = to_pg(sql);
        let s = self.note(self.client.borrow_mut().prepare(&pg)).with_context(|| format!("preparing: {pg}"))?;
        self.stmts.borrow_mut().insert(sql.to_owned(), s.clone());
        Ok(s)
    }
}

/// One Postgres connection with `cfg` (TLS with `tls`).
fn open(cfg: &postgres::Config, tls: Option<&rustls::ClientConfig>) -> std::result::Result<postgres::Client, postgres::Error> {
    match tls {
        Some(t) => cfg.connect(tokio_postgres_rustls::MakeRustlsConnect::new(t.clone())),
        None => cfg.connect(postgres::NoTls),
    }
}

/// `url` without its `sslmode` query parameter (the driver only knows `disable`/`prefer`/`require`), and that mode.
fn take_sslmode(url: &str) -> Result<(String, Option<String>)> {
    let Some((base, query)) = url.split_once('?') else { return Ok((url.to_owned(), None)) };
    let mut mode = None;
    let rest: Vec<&str> = query
        .split('&')
        .filter(|kv| match kv.split_once('=') {
            Some(("sslmode", v)) => {
                mode = Some(v.to_ascii_lowercase());
                false
            }
            _ => !kv.is_empty(),
        })
        .collect();
    Ok((if rest.is_empty() { base.to_owned() } else { format!("{base}?{}", rest.join("&")) }, mode))
}

/// rustls with the ring provider, trusting only the certificates in the PEM file `ca`.
fn tls_config(ca: &std::path::Path) -> Result<rustls::ClientConfig> {
    use rustls_pki_types::{CertificateDer, pem::PemObject};
    let mut roots = rustls::RootCertStore::empty();
    let mut n = 0;
    for cert in CertificateDer::pem_file_iter(ca).with_context(|| format!("reading the CA bundle {}", ca.display()))? {
        roots.add(cert.with_context(|| format!("a certificate in {}", ca.display()))?)?;
        n += 1;
    }
    anyhow::ensure!(n > 0, "{} holds no certificates", ca.display());
    Ok(rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

/// A connection URL without its password (for errors and logs).
pub fn redact(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(s), Some(at)) if at > s && url[s + 3..at].contains(':') => {
            let user = url[s + 3..at].split(':').next().unwrap_or("");
            format!("{}{user}:***{}", &url[..s + 3], &url[at..])
        }
        _ => url.to_owned(),
    }
}

/// `?N` / `?` placeholders to Postgres' `$N` (outside string literals and quoted names).
pub fn to_pg(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len() + 8);
    let mut chars = sql.chars().peekable();
    let (mut quote, mut next) = (None::<char>, 1usize);
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                out.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                out.push(c);
            }
            None if c == '?' => {
                let mut digits = String::new();
                while let Some(d) = chars.peek().filter(|d| d.is_ascii_digit()) {
                    digits.push(*d);
                    chars.next();
                }
                if digits.is_empty() {
                    out.push_str(&format!("${next}"));
                    next += 1;
                } else {
                    out.push('$');
                    out.push_str(&digits);
                }
            }
            None => out.push(c),
        }
    }
    out
}

impl postgres::types::ToSql for Val {
    fn to_sql(&self, ty: &postgres::types::Type, out: &mut bytes::BytesMut) -> std::result::Result<postgres::types::IsNull, Box<dyn std::error::Error + Sync + Send>> {
        use postgres::types::{IsNull, Type};
        let text = matches!(*ty, Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN) || ty.name() == "citext";
        match self {
            Val::Null => Ok(IsNull::Yes),
            Val::I(i) => match *ty {
                Type::INT8 => i.to_sql(ty, out),
                Type::INT4 => i32::try_from(*i)?.to_sql(ty, out),
                Type::INT2 => i16::try_from(*i)?.to_sql(ty, out),
                Type::FLOAT8 => (*i as f64).to_sql(ty, out),
                Type::FLOAT4 => (*i as f32).to_sql(ty, out),
                Type::BOOL => (*i != 0).to_sql(ty, out),
                _ if text => i.to_string().as_str().to_sql(ty, out),
                _ => Err(format!("an integer can't be sent as {ty}").into()),
            },
            Val::F(f) => match *ty {
                Type::FLOAT8 => f.to_sql(ty, out),
                Type::FLOAT4 => (*f as f32).to_sql(ty, out),
                _ if text => f.to_string().as_str().to_sql(ty, out),
                _ => Err(format!("a float can't be sent as {ty}").into()),
            },
            Val::T(s) if text => s.as_str().to_sql(ty, out),
            Val::T(s) if *ty == Type::BYTEA => s.as_bytes().to_sql(ty, out),
            Val::T(_) => Err(format!("text can't be sent as {ty}").into()),
            Val::B(b) if *ty == Type::BYTEA => b.as_slice().to_sql(ty, out),
            Val::B(_) => Err(format!("bytes can't be sent as {ty}").into()),
        }
    }

    fn accepts(_: &postgres::types::Type) -> bool {
        true
    }

    postgres::types::to_sql_checked!();
}

/// A column decoded from Postgres' binary format into a [`Val`].
struct PgVal(Val);

impl<'a> postgres::types::FromSql<'a> for PgVal {
    fn from_sql(ty: &postgres::types::Type, raw: &'a [u8]) -> std::result::Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        use postgres::types::Type;
        Ok(PgVal(match *ty {
            Type::INT8 => Val::I(i64::from_sql(ty, raw)?),
            Type::INT4 => Val::I(i32::from_sql(ty, raw)? as i64),
            Type::INT2 => Val::I(i16::from_sql(ty, raw)? as i64),
            Type::FLOAT8 => Val::F(f64::from_sql(ty, raw)?),
            Type::FLOAT4 => Val::F(f32::from_sql(ty, raw)? as f64),
            Type::BOOL => Val::I(bool::from_sql(ty, raw)? as i64),
            Type::BYTEA => Val::B(raw.to_vec()),
            Type::NUMERIC => numeric(raw)?,
            Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN => Val::T(std::str::from_utf8(raw)?.to_owned()),
            _ if ty.name() == "citext" => Val::T(std::str::from_utf8(raw)?.to_owned()),
            _ => return Err(format!("unsupported column type {ty}").into()),
        }))
    }

    fn from_sql_null(_: &postgres::types::Type) -> std::result::Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(PgVal(Val::Null))
    }

    fn accepts(_: &postgres::types::Type) -> bool {
        true
    }
}

/// Postgres' binary NUMERIC (what `SUM` of a BIGINT returns): a whole number as [`Val::I`], else [`Val::F`].
fn numeric(raw: &[u8]) -> std::result::Result<Val, Box<dyn std::error::Error + Sync + Send>> {
    let word = |i: usize| -> std::result::Result<i16, Box<dyn std::error::Error + Sync + Send>> { Ok(i16::from_be_bytes(raw.get(i..i + 2).ok_or("short numeric")?.try_into()?)) };
    let (n, weight, sign) = (word(0)? as usize, word(2)? as i32, word(4)? as u16);
    if sign == 0xC000 {
        return Ok(Val::F(f64::NAN));
    }
    // Base-10000 digits; digit k is worth 10000^(weight - k).
    let (mut whole, mut approx, mut fraction) = (Some(0i128), 0f64, false);
    for k in 0..n {
        let d = word(8 + 2 * k)? as i128;
        let power = weight - k as i32;
        approx += d as f64 * 10_000f64.powi(power);
        if power < 0 {
            fraction |= d != 0;
        } else {
            whole = whole.and_then(|w| 10_000i128.checked_pow(power as u32).and_then(|m| d.checked_mul(m)).and_then(|x| w.checked_add(x)));
        }
    }
    let neg = sign == 0x4000;
    Ok(match whole.filter(|_| !fraction).and_then(|w| i64::try_from(if neg { -w } else { w }).ok()) {
        Some(i) => Val::I(i),
        None => Val::F(if neg { -approx } else { approx }),
    })
}

impl Db for PgDb {
    fn kind(&self) -> Kind {
        Kind::Postgres
    }

    fn as_dyn(&self) -> &dyn Db {
        self
    }

    fn exec_vals(&self, sql: &str, p: &[Val]) -> Result<usize> {
        let st = self.stmt(sql)?;
        let refs: Vec<&(dyn postgres::types::ToSql + Sync)> = p.iter().map(|v| v as &(dyn postgres::types::ToSql + Sync)).collect();
        let n = self.note(self.client.borrow_mut().execute(&st, &refs)).with_context(|| format!("executing: {}", to_pg(sql)))?;
        Ok(n as usize)
    }

    fn rows_vals(&self, sql: &str, p: &[Val]) -> Result<Vec<Row>> {
        let st = self.stmt(sql)?;
        let refs: Vec<&(dyn postgres::types::ToSql + Sync)> = p.iter().map(|v| v as &(dyn postgres::types::ToSql + Sync)).collect();
        let rows = self.note(self.client.borrow_mut().query(&st, &refs)).with_context(|| format!("querying: {}", to_pg(sql)))?;
        rows.iter().map(|r| Ok(Row((0..r.len()).map(|i| r.try_get::<_, PgVal>(i).map(|v| v.0)).collect::<std::result::Result<Vec<_>, _>>()?))).collect()
    }

    fn realm(&self) -> &str {
        &self.realm
    }

    fn set_realm(&mut self, realm: &str) -> Result<()> {
        self.note(self.client.borrow_mut().execute("SELECT set_config('openhl.realm', $1, false)", &[&realm])).context("setting the session's realm")?;
        self.realm = realm.to_owned();
        Ok(())
    }

    fn batch(&self, sql: &str) -> Result<()> {
        if sql.trim() == "COMMIT" {
            // Phase 6a: a drop while COMMIT is on the wire leaves it unknown whether it landed; the transaction's
            // id (none for a read-only one) lets the reconnect ask (`txid_status`) instead of guessing.
            let xid: Option<i64> = self.note(self.client.borrow_mut().query_one("SELECT txid_current_if_assigned()", &[])).context("commit: the transaction's id")?.get(0);
            let r = self.note(self.client.borrow_mut().batch_execute(sql));
            if r.is_err() && self.broken.get() {
                self.doubt.set(xid);
            }
            return r.context("COMMIT");
        }
        self.note(self.client.borrow_mut().batch_execute(sql)).with_context(|| format!("batch: {}", sql.chars().take(120).collect::<String>()))?;
        if let Some(at) = sql.find("SET search_path") {
            *self.path.borrow_mut() = Some(sql[at..].split(';').next().unwrap_or_default().to_owned());
        }
        // DDL can change what a cached plan returns.
        if !matches!(sql.trim(), "BEGIN" | "ROLLBACK") {
            self.stmts.borrow_mut().clear();
        }
        Ok(())
    }

    fn lost(&self) -> bool {
        self.broken.get() || self.client.borrow().is_closed()
    }

    fn dropped(&self) -> bool {
        self.broken.get()
    }

    fn reconnect(&mut self) -> Result<()> {
        let client = open(&self.cfg, self.tls.as_ref()).context("reconnecting to the store")?;
        *self.client.get_mut() = client;
        self.stmts.get_mut().clear();
        self.broken.set(false);
        if let Some(path) = self.path.get_mut().clone() {
            let r = self.client.get_mut().batch_execute(&path);
            self.note(r).context("setting the session's search path")?;
        }
        if !self.realm.is_empty() {
            let realm = self.realm.clone();
            self.set_realm(&realm)?;
        }
        Ok(())
    }

    fn in_doubt(&mut self) -> Result<Option<bool>> {
        let Some(xid) = self.doubt.take() else { return Ok(None) };
        let status: Option<String> = self.note(self.client.borrow_mut().query_one("SELECT txid_status($1)", &[&xid])).context("txid_status")?.get(0);
        Ok(Some(status.as_deref() == Some("committed")))
    }

    fn leases(&self) -> Option<&super::realm::LeaseBook> {
        Some(&self.leases)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_become_dollars() {
        assert_eq!(to_pg("SELECT a FROM t WHERE x = ?1 AND y = ?2 OR z = ?1"), "SELECT a FROM t WHERE x = $1 AND y = $2 OR z = $1");
        assert_eq!(to_pg("INSERT INTO t VALUES (?, ?)"), "INSERT INTO t VALUES ($1, $2)");
        assert_eq!(to_pg("SELECT '?1' || ?1"), "SELECT '?1' || $1", "not inside a string literal");
        assert_eq!(redact("postgres://openhl:secret@db.example:5432/openhl"), "postgres://openhl:***@db.example:5432/openhl");
        assert_eq!(redact("postgres://openhl@db.example/openhl"), "postgres://openhl@db.example/openhl", "no password, nothing hidden");
    }

    #[test]
    fn sslmode_is_taken_from_the_url() {
        assert_eq!(take_sslmode("postgres://u@h/db").unwrap(), ("postgres://u@h/db".to_owned(), None));
        assert_eq!(take_sslmode("postgres://u@h/db?sslmode=verify-full").unwrap(), ("postgres://u@h/db".to_owned(), Some("verify-full".to_owned())));
        assert_eq!(take_sslmode("postgres://u@h/db?application_name=x&sslmode=require").unwrap(), ("postgres://u@h/db?application_name=x".to_owned(), Some("require".to_owned())));
        let e = PgDb::connect_with("postgres://u@127.0.0.1:1/db?sslmode=require", None).err().unwrap();
        assert!(format!("{e:#}").contains("OPENHL_PG_CA"), "require without a CA is refused before connecting: {e:#}");
        assert!(PgDb::connect_with("postgres://u@127.0.0.1:1/db?sslmode=allow", None).is_err());
    }

    /// TLS against a Postgres with a certificate for `localhost` (`OPENHL_TEST_PG_TLS_URL`, a
    /// `postgres://...@localhost:.../db` URL; `OPENHL_TEST_PG_CA` its CA and `OPENHL_TEST_PG_OTHER_CA` an
    /// unrelated one; skipped when unset): verified when the chain and the host match, refused otherwise.
    #[test]
    fn tls_verifies_the_server_certificate() {
        let (Some(url), Some(ca), Some(other)) = (
            std::env::var("OPENHL_TEST_PG_TLS_URL").ok().filter(|u| !u.is_empty()),
            std::env::var_os("OPENHL_TEST_PG_CA").map(std::path::PathBuf::from),
            std::env::var_os("OPENHL_TEST_PG_OTHER_CA").map(std::path::PathBuf::from),
        ) else {
            return;
        };
        let full = format!("{url}?sslmode=verify-full");
        let db: Box<dyn Db + Send> = Box::new(PgDb::connect_with(&full, Some(&ca)).unwrap());
        let on: bool = db.query_row("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()", params![], |r| r.get(0)).unwrap();
        assert!(on, "the session is encrypted");
        assert!(PgDb::connect_with(&url, Some(&ca)).is_ok(), "a CA alone turns TLS on");
        let e = PgDb::connect_with(&full, Some(&other)).err().expect("an unrelated CA is refused");
        assert!(format!("{e:#}").to_lowercase().contains("certificate"), "{e:#}");
        let by_ip = full.replace("@localhost:", "@127.0.0.1:");
        assert_ne!(by_ip, full, "the URL names localhost");
        let e = PgDb::connect_with(&by_ip, Some(&ca)).err().expect("a certificate for another host is refused");
        assert!(format!("{e:#}").to_lowercase().contains("certificate"), "{e:#}");
        eprintln!("tls: encrypted and verified; unrelated CA refused; host mismatch refused ({e:#})");
    }

    #[test]
    fn values_round_trip_on_sqlite() {
        let mut db: Box<dyn Db + Send> = Box::new(SqliteDb::new(rusqlite::Connection::open_in_memory().unwrap()));
        db.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, n INTEGER, f REAL, s TEXT, b BLOB)").unwrap();
        {
            let tx = db.transaction().unwrap();
            tx.execute("INSERT INTO t (n, f, s, b) VALUES (?1, ?2, ?3, ?4)", params![7u32, 1.5f32, "x", &[1u8, 2][..]]).unwrap();
            // Dropped without commit: rolled back.
        }
        assert_eq!(db.query_row("SELECT COUNT(*) FROM t", params![], |r| r.get::<_, i64>(0)).unwrap(), 0);
        let tx = db.transaction().unwrap();
        let id: i64 = tx.query_row("INSERT INTO t (n, f, s, b) VALUES (?1, ?2, ?3, ?4) RETURNING id", params![7u32, 1.5f32, "x", &[1u8, 2][..]], |r| r.get(0)).unwrap();
        tx.execute("INSERT INTO t (n, s) VALUES (?1, ?2)", params![None::<i64>, Some("y")]).unwrap();
        tx.commit().unwrap();
        let (n, f, s, b): (u32, f32, String, Vec<u8>) = db.query_row("SELECT n, f, s, b FROM t WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!((n, f, s.as_str(), b), (7, 1.5, "x", vec![1, 2]));
        let all: Vec<Option<i64>> = db.prepare("SELECT n FROM t ORDER BY id").unwrap().query_map(params![], |r| r.get(0)).unwrap().collect::<Result<_>>().unwrap();
        assert_eq!(all, vec![Some(7), None]);
        assert!(db.query_row("SELECT n FROM t WHERE id = 99", params![], |r| r.get::<_, i64>(0)).optional().unwrap().is_none());
        let dup = db.execute("INSERT INTO t (id) VALUES (?1)", [id]).unwrap_err();
        assert!(is_unique_violation(&dup), "{dup:#}");
    }

    /// The Postgres half (`OPENHL_TEST_PG_URL`, a throwaway database; skipped when unset): every value kind
    /// round-trips, a `SUM` (NUMERIC) reads back as an integer, CITEXT compares case-insensitively, a dropped
    /// transaction rolls back and a duplicate key is a unique violation.
    #[test]
    fn values_round_trip_on_postgres() {
        let Some(url) = std::env::var("OPENHL_TEST_PG_URL").ok().filter(|u| !u.is_empty()) else { return };
        let schema = format!("dbt_{}_{}", std::process::id(), crate::store::now());
        let mut db: Box<dyn Db + Send> = Box::new(PgDb::connect(&url).unwrap());
        db.execute_batch(&format!("CREATE EXTENSION IF NOT EXISTS citext; CREATE SCHEMA {schema}; SET search_path TO {schema}, public")).unwrap();
        db.execute_batch("CREATE TABLE t (id BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, n BIGINT, f DOUBLE PRECISION, s CITEXT UNIQUE, b BYTEA)").unwrap();
        {
            let tx = db.transaction().unwrap();
            tx.execute("INSERT INTO t (n, s) VALUES (?1, ?2)", params![1, "gone"]).unwrap();
        }
        let id: i64 = db.query_row("INSERT INTO t (n, f, s, b) VALUES (?1, ?2, ?3, ?4) RETURNING id", params![7u32, 1.5f32, "Ada", &[1u8, 2][..]], |r| r.get(0)).unwrap();
        db.execute("INSERT INTO t (n, s) VALUES (?1, ?2)", params![u32::MAX, None::<String>]).unwrap();
        let (n, f, s, b): (u32, f32, String, Vec<u8>) = db.query_row("SELECT n, f, s, b FROM t WHERE s = ?1", ["ADA"], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
        assert_eq!((n, f, s.as_str(), b, id), (7, 1.5, "Ada", vec![1, 2], id));
        let sum: i64 = db.query_row("SELECT SUM(n) FROM t", params![], |r| r.get(0)).unwrap();
        assert_eq!(sum, 7 + u32::MAX as i64, "the rolled-back row isn't there; NUMERIC decodes");
        assert!(db.query_row("SELECT n FROM t WHERE s = 'gone'", params![], |r| r.get::<_, i64>(0)).optional().unwrap().is_none());
        let dup = db.execute("INSERT INTO t (s) VALUES (?1)", ["ada"]).unwrap_err();
        assert!(is_unique_violation(&dup), "{dup:#}");
        db.execute_batch(&format!("DROP SCHEMA {schema} CASCADE")).unwrap();
    }
}
