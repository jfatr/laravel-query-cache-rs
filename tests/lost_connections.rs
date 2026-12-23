//! laravel-rust 0.5 repeats a query once when its connection drops. These tests drop it at the
//! worst moment: the server has run the statement (and committed a write), and its reply is lost.
//!
//! They need a server, because SQLite has no connection to lose: set `POSTGRES_URL` or `MYSQL_URL`
//! with the driver's feature. Without one they check nothing, and
//! say `SKIPPED`.
#![cfg(any(feature = "database-postgres", feature = "database-mysql"))]

mod common;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use common::{ROLL_BACK, RecordingStore, skip};
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::db::{self, Driver, col};
use laravel::model::{create, model, update};
use laravel_query_cache::{QueryCacheable, Ttl};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[model(connection = "proxied")]
#[derive(Deserialize)]
struct Gadget {
    id: i64,
    code: String,
}

impl QueryCacheable for Gadget {
    fn query_cache_ttl() -> Option<Ttl> {
        Some(Ttl::seconds(3600))
    }
}

/// No `refresh_database`: it runs each test in a transaction, where the framework repeats nothing.
fn app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DB_CONNECTION", "sqlite")
        .with_env("DATABASE_URL", "sqlite::memory:")
        .with_env("CACHE_STORE", "memory")
        .with_events(|events, _| {
            laravel_query_cache::flush_on_write::<Gadget>(events);
        })
        .create()
}

/// A proxy in front of the database server that can lose a reply.
#[derive(Clone, Default)]
struct Proxy(Arc<Mutex<Fault>>);

#[derive(Default)]
struct Fault {
    /// The start of the statement whose reply is lost, until it's prepared.
    statement: Option<&'static str>,
    lost: usize,
}

impl Proxy {
    fn fault(&self) -> std::sync::MutexGuard<'_, Fault> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lose the reply to the next execution of a statement that contains `statement`.
    fn lose_reply_to(&self, statement: &'static str) -> laravel::Result<()> {
        // A new connection has no prepared statements, so the statement's text goes by again.
        db::connection("proxied")?.disconnect();
        self.fault().statement = Some(statement);
        Ok(())
    }

    /// How many replies were lost so far.
    fn lost(&self) -> usize {
        self.fault().lost
    }

    /// Wait until a reply is lost.
    async fn loses_a_reply(&self) {
        let lost = async {
            while self.lost() == 0 {
                tokio::task::yield_now().await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), lost)
            .await
            .expect("no reply was lost");
    }

    /// Whether `sent` prepares the statement to fail, which disarms the fault: the statement's
    /// second run, on a new connection, goes through.
    fn prepares(&self, sent: &[u8]) -> bool {
        let mut fault = self.fault();
        let found = fault.statement.is_some_and(|statement| {
            sent.windows(statement.len())
                .any(|window| window == statement.as_bytes())
        });
        if found {
            fault.statement = None;
        }
        found
    }

    async fn serve(self, mut client: TcpStream, server: String) -> std::io::Result<()> {
        let mut server = TcpStream::connect(server).await?;
        let (mut from_client, mut from_server) = (vec![0; 65536], vec![0; 65536]);
        // Both drivers prepare a statement in one round trip and execute it in the next.
        let mut prepared = false;
        loop {
            tokio::select! {
                read = client.read(&mut from_client) => {
                    let sent = &from_client[..read?];
                    if sent.is_empty() {
                        return Ok(());
                    }
                    server.write_all(sent).await?;
                    if prepared {
                        // The server replies once it has run the statement and committed it.
                        if server.read(&mut from_server).await? > 0 {
                            self.fault().lost += 1;
                        }
                        return Ok(());
                    }
                    prepared = self.prepares(sent);
                }
                read = server.read(&mut from_server) => {
                    let replied = &from_server[..read?];
                    if replied.is_empty() {
                        return Ok(());
                    }
                    client.write_all(replied).await?;
                }
            }
        }
    }
}

/// `url` pointed at `port` on this machine without TLS, which would hide the statements from the
/// proxy, and the server it named.
fn through(url: &str, port: u16) -> (String, String) {
    let start = url.find("://").expect("a URL") + 3;
    let end = url[start..].find('/').map_or(url.len(), |at| start + at);
    let host = url[start..end]
        .rfind('@')
        .map_or(start, |at| start + at + 1);
    let mut server = url[host..end].to_owned();
    if !server.contains(':') {
        server.push_str(if url.starts_with("mysql") {
            ":3306"
        } else {
            ":5432"
        });
    }
    let path = url[end..].split('?').next().unwrap_or_default();
    let plain = if url.starts_with("mysql") {
        "ssl-mode=disabled"
    } else {
        "sslmode=disable"
    };
    (
        format!("{}127.0.0.1:{port}{path}?{plain}", &url[..host]),
        server,
    )
}

/// The `proxied` connection, with one gadget (`a`) and codes that are unique if `unique`, or
/// `None` without a server.
async fn proxied(unique: bool) -> laravel::Result<Option<Proxy>> {
    let Ok(url) = std::env::var("POSTGRES_URL").or_else(|_| std::env::var("MYSQL_URL")) else {
        skip("set POSTGRES_URL or MYSQL_URL to lose a server's connection");
        return Ok(None);
    };
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (url, server) = through(&url, listener.local_addr()?.port());
    let proxy = Proxy::default();
    let serving = proxy.clone();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            tokio::spawn(serving.clone().serve(client, server.clone()));
        }
    });

    db::manager().add_connection("proxied", ConnectionConfig::new(url));
    let connection = db::connection("proxied")?;
    let id = match connection.driver() {
        Driver::Postgres => "bigserial primary key",
        _ => "bigint auto_increment primary key",
    };
    let unique = if unique { "unique" } else { "" };
    for sql in [
        "drop table if exists gadgets".to_owned(),
        format!("create table gadgets (id {id}, code varchar(20) not null {unique})"),
        "insert into gadgets (code) values ('a')".to_owned(),
    ] {
        connection
            .query(db::AssertSqlSafe(sql))
            .unprepared()
            .await?;
    }
    Ok(Some(proxy))
}

/// The codes, through the cache.
async fn cached_codes() -> laravel::Result<Vec<String>> {
    let gadgets = Gadget::cached()
        .query(|query| query.order_by(Gadget::id))
        .get()
        .await?;
    Ok(gadgets.into_iter().map(|gadget| gadget.code).collect())
}

/// The codes in the database.
async fn stored_codes() -> laravel::Result<Vec<String>> {
    db::connection("proxied")?
        .table("gadgets")
        .order_by("id")
        .pluck("code")
        .await
}

/// Change the gadget behind the cache's back: a query write dispatches no model events.
async fn rename_silently(code: &str) -> laravel::Result<()> {
    db::connection("proxied")?
        .table("gadgets")
        .filter(col("id").eq(1))
        .update(db::Values::new().set("code", code.to_owned()))
        .await?;
    Ok(())
}

#[laravel::test(app = app)]
async fn a_repeated_read_is_cached_once() -> laravel::Result<()> {
    let Some(proxy) = proxied(false).await? else {
        return Ok(());
    };
    let puts = Arc::new(Mutex::new(Vec::new()));
    laravel::cache::manager().add_store("recording", RecordingStore::new(Arc::clone(&puts)));
    let query = Gadget::cached().cache_store("recording");

    proxy.lose_reply_to("select")?;
    assert_eq!(query.get().await?[0].code, "a");
    assert_eq!(proxy.lost(), 1, "the read ran twice");
    let written = puts.lock().unwrap_or_else(PoisonError::into_inner).len();
    assert_eq!(written, 1, "one entry, written once");

    rename_silently("b").await?;
    assert_eq!(query.get().await?[0].code, "a", "served from the cache");
    Ok(())
}

#[laravel::test(app = app)]
async fn a_flush_while_a_read_is_repeated_leaves_no_stale_entry() -> laravel::Result<()> {
    let Some(proxy) = proxied(false).await? else {
        return Ok(());
    };
    // Another task writes and flushes once the first run's reply is lost. Whichever row the second
    // run reads, it's stored under the tag version from before the flush.
    proxy.lose_reply_to("select")?;
    let (read, written) = tokio::join!(cached_codes(), async {
        proxy.loses_a_reply().await;
        rename_silently("b").await?;
        Gadget::flush_query_cache().await
    });
    read?;
    written?;
    assert_eq!(cached_codes().await?, ["b"]);
    Ok(())
}

#[laravel::test(app = app)]
async fn a_repeated_update_flushes() -> laravel::Result<()> {
    let Some(proxy) = proxied(false).await? else {
        return Ok(());
    };
    assert_eq!(cached_codes().await?, ["a"]);
    let mut gadgets = Gadget::cached().get().await?;
    let gadget = &mut gadgets[0];

    // The second run changes no row on MySQL, which counts only rows whose values change.
    proxy.lose_reply_to("update")?;
    update!(gadget { code: "b" }).await?;
    assert_eq!(proxy.lost(), 1);
    assert_eq!(cached_codes().await?, ["b"]);
    Ok(())
}

#[laravel::test(app = app)]
async fn a_repeated_delete_flushes_though_its_second_run_finds_no_row() -> laravel::Result<()> {
    let Some(proxy) = proxied(false).await? else {
        return Ok(());
    };
    assert_eq!(cached_codes().await?, ["a"]);
    let gadget = Gadget::cached().get().await?.remove(0);

    proxy.lose_reply_to("delete")?;
    gadget.delete().await?;
    assert_eq!(proxy.lost(), 1);
    assert_eq!(cached_codes().await?, Vec::<String>::new());
    Ok(())
}

#[laravel::test(app = app)]
async fn a_repeated_create_flushes_and_the_cache_shows_both_rows() -> laravel::Result<()> {
    let Some(proxy) = proxied(false).await? else {
        return Ok(());
    };
    assert_eq!(cached_codes().await?, ["a"]);

    proxy.lose_reply_to("insert")?;
    create!(Gadget { code: "b" }).await?;
    assert_eq!(proxy.lost(), 1);
    // Nothing stops the second insert, as laravel-rust's upgrade guide warns.
    assert_eq!(stored_codes().await?, ["a", "b", "b"]);
    assert_eq!(cached_codes().await?, ["a", "b", "b"]);
    Ok(())
}

/// The case the README tells applications to flush by hand. The first insert was committed, the
/// second one hits the unique key, and the framework reports a row it didn't create: no `Created`.
#[laravel::test(app = app)]
async fn a_repeated_create_that_hits_a_unique_key_flushes_nothing() -> laravel::Result<()> {
    let Some(proxy) = proxied(true).await? else {
        return Ok(());
    };
    assert_eq!(cached_codes().await?, ["a"]);

    proxy.lose_reply_to("insert")?;
    let error = create!(Gadget { code: "b" }).await.unwrap_err();
    assert!(db::is_unique_violation(&error), "{error}");
    assert_eq!(proxy.lost(), 1);
    assert_eq!(stored_codes().await?, ["a", "b"]);
    assert_eq!(cached_codes().await?, ["a"], "stale");

    // `first_or_create` finds the row its own first insert wrote, and succeeds.
    proxy.lose_reply_to("insert")?;
    let found =
        Gadget::first_or_create(Gadget::code.eq("c"), create!(Gadget { code: "c" })).await?;
    assert_eq!(found.code, "c");
    assert_eq!(proxy.lost(), 2);
    assert_eq!(cached_codes().await?, ["a"], "stale");

    Gadget::flush_query_cache().await?;
    assert_eq!(cached_codes().await?.len(), 3);
    Ok(())
}

#[laravel::test(app = app)]
async fn a_write_lost_in_a_transaction_is_not_repeated_and_flushes_nothing() -> laravel::Result<()>
{
    let Some(proxy) = proxied(false).await? else {
        return Ok(());
    };
    assert_eq!(cached_codes().await?, ["a"]);
    let key = Gadget::cached().cache_key("get").await?;

    proxy.lose_reply_to("insert")?;
    let failed: laravel::Result<()> = db::connection("proxied")?
        .transaction(async |_tx| {
            create!(Gadget { code: "b" }).await?;
            Err(laravel::Error::msg(ROLL_BACK))
        })
        .await;
    let error = failed.unwrap_err();
    assert!(db::is_lost_connection(&error), "{error}");
    assert_eq!(proxy.lost(), 1);
    assert_eq!(stored_codes().await?, ["a"], "the server rolled back");
    assert_eq!(
        Gadget::cached().cache_key("get").await?,
        key,
        "nothing was flushed"
    );
    Ok(())
}
