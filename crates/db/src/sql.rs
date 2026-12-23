use std::cell::RefCell;
use std::collections::HashMap;

use rusqlite::types::FromSql;
use rusqlite::{Connection, Params, Row, Statement};

use crate::error::Result;

/// `Connection::execute` and `Connection::query_row` through the connection's statement cache,
/// so a query is compiled once per connection rather than on every call (Active Record keeps a
/// prepared-statement cache per connection too).
pub trait CachedStatements {
    fn execute_cached(&self, sql: &str, params: impl Params) -> rusqlite::Result<usize>;

    fn query_row_cached<T>(
        &self,
        sql: &str,
        params: impl Params,
        map: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T>;
}

impl CachedStatements for Connection {
    fn execute_cached(&self, sql: &str, params: impl Params) -> rusqlite::Result<usize> {
        self.prepare_cached(sql)?.execute(params)
    }

    fn query_row_cached<T>(
        &self,
        sql: &str,
        params: impl Params,
        map: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        self.prepare_cached(sql)?.query_row(params, map)
    }
}

/// `?, ?, ?`
pub fn placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
}

pub fn query_all<T>(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let _columns = Columns::enter(sql, &stmt);
    let rows = stmt.query_map(params, map)?;
    Ok(rows.collect::<rusqlite::Result<Vec<T>>>()?)
}

/// `row.get(name)`, finding each name's column once per query text rather than once per row:
/// `Row::get` compares the name with every column's before it.
pub fn field<T: FromSql>(row: &Row<'_>, name: &'static str) -> rusqlite::Result<T> {
    let index = COLUMNS.with_borrow_mut(|columns| match columns {
        Some(columns) => columns.index(row.as_ref(), name),
        None => row.as_ref().column_index(name),
    })?;
    row.get(index)
}

thread_local! {
    static COLUMNS: RefCell<Option<Columns>> = const { RefCell::new(None) };
    /// The columns found by queries that finished, by their text and how many columns it gave.
    static KNOWN: RefCell<HashMap<(String, usize), Found>> = RefCell::default();
}

type Found = Vec<(&'static str, usize)>;

/// Query texts [`KNOWN`] keeps per thread; past it, it starts over.
const KNOWN_QUERIES: usize = 512;

/// The columns found so far in the statement the innermost running [`query_all`] or
/// [`query_one`] reads.
struct Columns {
    /// Its address, which no other statement has while that query holds it.
    statement: usize,
    /// Its place in [`KNOWN`]; none for a text too long to be worth hashing again.
    query: Option<(String, usize)>,
    found: Found,
    /// Where the next name probably is: a type reads its fields in one order for every row.
    next: usize,
}

impl Columns {
    fn enter(sql: &str, statement: &Statement<'_>) -> ColumnsScope {
        let query = (sql.len() <= 2048).then(|| (sql.to_owned(), statement.column_count()));
        let found = query
            .as_ref()
            .and_then(|query| KNOWN.with_borrow_mut(|known| known.remove(query)));
        ColumnsScope(COLUMNS.replace(Some(Self {
            statement: std::ptr::from_ref(statement).addr(),
            query,
            found: found.unwrap_or_default(),
            next: 0,
        })))
    }

    fn index(&mut self, statement: &Statement<'_>, name: &'static str) -> rusqlite::Result<usize> {
        if self.statement != std::ptr::from_ref(statement).addr() {
            // A row of another query, made while mapping one of this one's.
            return statement.column_index(name);
        }
        let at = match self.found.get(self.next) {
            Some((found, _)) if *found == name => self.next,
            _ => match self.found.iter().position(|(found, _)| *found == name) {
                Some(at) => at,
                None => {
                    self.found.push((name, statement.column_index(name)?));
                    self.found.len() - 1
                }
            },
        };
        self.next = at + 1;
        if self.next == self.found.len() {
            self.next = 0;
        }
        Ok(self.found[at].1)
    }
}

/// Keeps what the query found for its next run, and puts back the enclosing query's columns.
struct ColumnsScope(Option<Columns>);

impl Drop for ColumnsScope {
    fn drop(&mut self) {
        let Some(done) = COLUMNS.replace(self.0.take()) else {
            return;
        };
        let Some(query) = done.query.filter(|_| !done.found.is_empty()) else {
            return;
        };
        KNOWN.with_borrow_mut(|known| {
            if known.len() >= KNOWN_QUERIES {
                known.clear();
            }
            known.insert(query, done.found);
        });
    }
}

pub fn query_one<T>(
    conn: &Connection,
    sql: &str,
    params: impl Params,
    map: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Option<T>> {
    use rusqlite::OptionalExtension;
    let mut stmt = conn.prepare_cached(sql)?;
    let _columns = Columns::enter(sql, &stmt);
    Ok(stmt.query_row(params, map).optional()?)
}

pub fn count(conn: &Connection, sql: &str, params: impl Params) -> Result<i64> {
    Ok(conn.prepare_cached(sql)?.query_row(params, |r| r.get(0))?)
}

pub fn exists(conn: &Connection, sql: &str, params: impl Params) -> Result<bool> {
    Ok(conn.prepare_cached(sql)?.exists(params)?)
}

/// `SecureRandom.alphanumeric(n)`
pub fn alphanumeric(n: usize) -> String {
    #[cfg(test)]
    if let Some(value) = FIXTURE_ALPHANUMERIC.with(|fixture| {
        fixture.borrow_mut().as_mut().map(|(values, calls)| {
            calls.push(n);
            values.pop_front().expect("fixture entropy exhausted")
        })
    }) {
        return value;
    }

    use rand::Rng;
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::rng();
    (0..n)
        .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
        .collect()
}

/// `SecureRandom.base58(n)`, as `has_secure_token` uses it.
pub fn base58(n: usize) -> String {
    use rand::Rng;
    const CHARS: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    let mut rng = rand::rng();
    (0..n)
        .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
        .collect()
}

/// `SecureRandom.uuid` / `Random.uuid`
pub fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
type FixtureAlphanumeric = (std::collections::VecDeque<String>, Vec<usize>);
#[cfg(test)]
thread_local! { static FIXTURE_ALPHANUMERIC: std::cell::RefCell<Option<FixtureAlphanumeric>> = const {std::cell::RefCell::new(None)}; }
#[cfg(test)]
pub(crate) fn with_fixture_alphanumeric<T>(
    tokens: &[&str],
    run: impl FnOnce() -> T,
) -> (T, Vec<usize>) {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            FIXTURE_ALPHANUMERIC.with(|v| {
                v.borrow_mut().take();
            });
        }
    }
    FIXTURE_ALPHANUMERIC.with(|v| {
        assert!(v.borrow().is_none());
        *v.borrow_mut() = Some((tokens.iter().map(|v| (*v).into()).collect(), vec![]));
    });
    let _clear = Clear;
    let value = run();
    let calls = FIXTURE_ALPHANUMERIC.with(|v| v.borrow().as_ref().unwrap().1.clone());
    (value, calls)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(row: &Row<'_>) -> rusqlite::Result<(i64, String, i64)> {
        // Out of the columns' order, with one name that two columns have.
        Ok((field(row, "b")?, field(row, "a")?, field(row, "b")?))
    }

    #[test]
    fn fields_are_the_first_column_of_their_name_in_nested_queries_too() {
        let conn = Connection::open_in_memory().unwrap();
        let outer = "SELECT 'x' || value AS a, value AS b, 9 AS b FROM json_each('[1,2,3]')";
        let inner = "SELECT 7 AS c, 5 AS b, 'y' AS a";
        let rows = query_all(&conn, outer, [], |row| {
            let before = read(row)?;
            let one = query_one(&conn, inner, [], read).unwrap();
            let all = query_all(&conn, inner, [], read).unwrap();
            assert_eq!(one, Some((5, "y".to_owned(), 5)));
            assert_eq!(all, [(5, "y".to_owned(), 5)]);
            assert_eq!(read(row)?, before);
            Ok(before)
        })
        .unwrap();
        assert_eq!(rows, [1, 2, 3].map(|n| (n, format!("x{n}"), n)));
        let missing = query_all(&conn, inner, [], |row| field::<i64>(row, "nope"));
        assert!(missing.unwrap_err().to_string().contains("nope"));
        assert!(COLUMNS.with_borrow(|columns| columns.is_none()));
    }
}
