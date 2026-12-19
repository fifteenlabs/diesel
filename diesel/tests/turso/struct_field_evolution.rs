//! A STRUCT type whose fields change after rows were written.
//!
//! Turso changes a struct type in place — `ALTER TYPE t ADD FIELD`,
//! `DROP FIELD`, `RENAME FIELD` and `ALTER FIELD … TYPE` rewrite the
//! declaration and not one row — so after any of them the database holds
//! records of two ages under one type. The engine reads both by position:
//! a field a record is too short to have is NULL, and the position of a
//! dropped field stays where it was, as a tombstone that the declaration
//! spells `DROPPED`.
//!
//! The derive has to read and write the same way, or the first `ALTER TYPE`
//! an app ships makes every older row undecodable. What that takes:
//!
//! * **A short record is an old record.** Fewer values than the Rust type
//!   has fields decodes, with the missing trailing fields NULL: `None` for
//!   an `Option`, the field's own error for anything else. More values than
//!   the Rust type has fields is a *newer* declaration than this build knows
//!   and stays an error — a build must not guess at a layout it has never
//!   seen.
//! * **`#[union(dropped)]` holds a position.** A `()` field that encodes
//!   NULL, skips whatever an old row still has there, and is `DROPPED` in
//!   `create_type_sql`, so the fields after it keep their ordinals on the
//!   wire and in the DDL.
//! * **The declaration check still means something.** The text Turso keeps
//!   after an `ALTER TYPE` compares equal to the derive's, and a mapping
//!   that disagrees about a field, a label, an order or where the tombstone
//!   is — is still reported.
//!
//! Every test here runs the real statements against the real engine and
//! then reads the result both ways: the engine's rows through the derive,
//! and the derive's rows through the engine, by field name.

use anyhow::Result;
use diesel::async_dsl::RunQueryDsl;
use diesel::connection::{AsyncConnection, SimpleAsyncConnection};
use diesel::deserialize::FromSqlRow;
use diesel::expression::AsExpression;
use diesel::prelude::*;
use diesel::turso::TursoConnection;
use diesel::turso::probe::{DeclaredType, verify_declared_types};
use diesel::turso::union::{
    CompositeExpressionMethods, DecodeError, TaggedUnion, UnionExpressionMethods, UnionSchema,
    UnionStructPayload, wire,
};
use diesel::{UnionSchema as DeriveUnionSchema, UnionStructPayload as DeriveUnionStructPayload};

// ── the type, before and after ───────────────────────────────────────────
//
// One SQL type, `telegram_t`, inside one union, `social`, mapped four ways:
// as a boxed payload and as an inline struct variant, each as the first
// release declared it (`v1`) and as it is after
//
//     ALTER TYPE telegram_t ADD FIELD access_hash INT;
//     ALTER TYPE telegram_t RENAME FIELD username TO handle;
//     ALTER TYPE telegram_t DROP FIELD photo_id;
//
// (`v2`). The two shapes must stay byte-identical — boxing is a memory
// decision — so everything below is asserted for both.

const TABLE: &str = "CREATE TABLE contacts(id INTEGER PRIMARY KEY, s social NOT NULL) STRICT";

const ALTERS: &str = "ALTER TYPE telegram_t ADD FIELD access_hash INT;
                      ALTER TYPE telegram_t RENAME FIELD username TO handle;
                      ALTER TYPE telegram_t DROP FIELD photo_id;";

/// What Turso keeps for `telegram_t` after [`ALTERS`]: re-rendered from its
/// AST, so with a space before the field list, and `DROPPED` where
/// `photo_id` was.
const STORED_AFTER: &str =
    "CREATE TYPE telegram_t AS STRUCT (chat_id INT, handle TEXT, DROPPED, access_hash INT)";

mod boxed_v1 {
    use super::*;

    #[derive(Debug, PartialEq, Clone, DeriveUnionStructPayload)]
    pub struct Telegram {
        pub chat_id: i64,
        pub username: String,
        pub photo_id: Option<String>,
    }

    #[derive(
        Debug,
        PartialEq,
        Clone,
        FromSqlRow,
        AsExpression,
        diesel::query_builder::QueryId,
        DeriveUnionSchema,
    )]
    #[diesel(sql_type = TaggedUnion<Social>)]
    #[union(name = "social")]
    pub enum Social {
        #[union(boxed, struct_type = "telegram_t")]
        Telegram(Box<Telegram>),
        Slack(String),
    }

    diesel::table! {
        use diesel::sql_types::*;
        use diesel::turso::union::TaggedUnion;
        use super::Social;
        contacts(id) { id -> BigInt, s -> TaggedUnion<Social>, }
    }
}

mod boxed_v2 {
    use super::*;

    #[derive(Debug, PartialEq, Clone, DeriveUnionStructPayload)]
    pub struct Telegram {
        pub chat_id: i64,
        pub handle: String,
        #[union(dropped)]
        pub photo_id: (),
        pub access_hash: Option<i64>,
    }

    #[derive(
        Debug,
        PartialEq,
        Clone,
        FromSqlRow,
        AsExpression,
        diesel::query_builder::QueryId,
        DeriveUnionSchema,
    )]
    #[diesel(sql_type = TaggedUnion<Social>)]
    #[union(name = "social")]
    pub enum Social {
        #[union(boxed, struct_type = "telegram_t")]
        Telegram(Box<Telegram>),
        Slack(String),
    }

    diesel::table! {
        use diesel::sql_types::*;
        use diesel::turso::union::TaggedUnion;
        use super::Social;
        contacts(id) { id -> BigInt, s -> TaggedUnion<Social>, }
    }
}

mod inline_v1 {
    use super::*;

    #[derive(
        Debug,
        PartialEq,
        Clone,
        FromSqlRow,
        AsExpression,
        diesel::query_builder::QueryId,
        DeriveUnionSchema,
    )]
    #[diesel(sql_type = TaggedUnion<Social>)]
    #[union(name = "social")]
    pub enum Social {
        #[union(struct_type = "telegram_t")]
        Telegram {
            chat_id: i64,
            username: String,
            photo_id: Option<String>,
        },
        Slack(String),
    }

    diesel::table! {
        use diesel::sql_types::*;
        use diesel::turso::union::TaggedUnion;
        use super::Social;
        contacts(id) { id -> BigInt, s -> TaggedUnion<Social>, }
    }
}

mod inline_v2 {
    use super::*;

    #[derive(
        Debug,
        PartialEq,
        Clone,
        FromSqlRow,
        AsExpression,
        diesel::query_builder::QueryId,
        DeriveUnionSchema,
    )]
    #[diesel(sql_type = TaggedUnion<Social>)]
    #[union(name = "social")]
    pub enum Social {
        #[union(struct_type = "telegram_t")]
        Telegram {
            chat_id: i64,
            handle: String,
            #[union(dropped)]
            photo_id: (),
            access_hash: Option<i64>,
        },
        Slack(String),
    }

    diesel::table! {
        use diesel::sql_types::*;
        use diesel::turso::union::TaggedUnion;
        use super::Social;
        contacts(id) { id -> BigInt, s -> TaggedUnion<Social>, }
    }
}

// ── helpers ──────────────────────────────────────────────────────────────

/// Each row of a raw query as one string, `|` between columns, a blob in
/// hex — the engine's own answer, with no derive between it and the test.
async fn engine_rows(conn: &TursoConnection, sql: &str) -> Result<Vec<String>> {
    let mut rows = conn.raw().query(sql, ()).await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        let mut cells = Vec::new();
        for i in 0..row.column_count() {
            cells.push(match row.get_value(i)? {
                turso::Value::Null => "NULL".to_string(),
                turso::Value::Integer(n) => n.to_string(),
                turso::Value::Real(f) => f.to_string(),
                turso::Value::Text(s) => s,
                turso::Value::Blob(b) => b.iter().map(|byte| format!("{byte:02X}")).collect(),
            });
        }
        out.push(cells.join("|"));
    }
    Ok(out)
}

/// The one blob a single-row, single-column query returns.
async fn engine_blob(conn: &TursoConnection, sql: &str) -> Result<Vec<u8>> {
    let mut rows = conn.raw().query(sql, ()).await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("no row: {sql}"))?;
    match row.get_value(0)? {
        turso::Value::Blob(bytes) => Ok(bytes),
        other => anyhow::bail!("not a blob: {other:?} from {sql}"),
    }
}

/// A stored union value through the derive's decoder, with nothing of
/// diesel's row machinery around it.
fn decode<T: UnionSchema>(blob: &[u8]) -> std::result::Result<T, DecodeError> {
    let (tag, outer) = wire::decode_union(blob)?;
    T::decode(tag, outer)
}

/// The bytes the derive binds for a value.
fn encode<T: UnionSchema>(value: &T) -> Result<Vec<u8>> {
    let outer = value.encode_outer().map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(wire::encode_union(value.tag_index(), outer))
}

async fn verified(conn: &TursoConnection, types: &[DeclaredType]) -> Result<()> {
    verify_declared_types(conn, types, &[])
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
}

async fn drifted(conn: &TursoConnection, types: &[DeclaredType]) -> Result<String> {
    match verify_declared_types(conn, types, &[]).await {
        Ok(()) => anyhow::bail!("no drift was reported"),
        Err(e) => Ok(e.to_string()),
    }
}

/// What the engine says the rows are, read by field name. The dropped
/// field's name is not there to read; the renamed one is read by its new
/// name, in rows of both ages.
async fn rows_by_name(conn: &TursoConnection) -> Result<Vec<String>> {
    engine_rows(
        conn,
        "SELECT id, union_tag(s), s.telegram.chat_id, s.telegram.handle, \
         s.telegram.access_hash FROM contacts ORDER BY id",
    )
    .await
}

/// The same value as `union_value` and `struct_pack` write it.
async fn engine_bytes(conn: &TursoConnection, expr: &str) -> Result<Vec<u8>> {
    conn.raw()
        .execute(
            &format!("INSERT OR REPLACE INTO contacts VALUES (1000, {expr})"),
            (),
        )
        .await?;
    let bytes = engine_blob(conn, "SELECT s FROM contacts WHERE id = 1000").await?;
    conn.raw()
        .execute("DELETE FROM contacts WHERE id = 1000", ())
        .await?;
    Ok(bytes)
}

// ── 1. a boxed payload ───────────────────────────────────────────────────

#[tokio::test(flavor = "current_thread")]
async fn a_boxed_payload_follows_its_struct_type() -> Result<()> {
    use boxed_v2::{contacts, social, telegram};

    let mut conn = TursoConnection::establish(":memory:").await?;
    conn.batch_execute(&boxed_v1::Social::create_type_sql())
        .await?;
    conn.batch_execute(TABLE).await?;
    verified(&conn, diesel::declared_types![boxed_v1::Social]).await?;

    // A row of the first release.
    diesel::insert_into(boxed_v1::contacts::table)
        .values((
            boxed_v1::contacts::id.eq(1),
            boxed_v1::contacts::s.eq(boxed_v1::Social::Telegram(Box::new(boxed_v1::Telegram {
                chat_id: 7,
                username: "alice".into(),
                photo_id: Some("p1".into()),
            }))),
        ))
        .execute(&mut conn)
        .await?;
    let old_bytes = engine_blob(&conn, "SELECT s FROM contacts WHERE id = 1").await?;

    conn.batch_execute(ALTERS).await?;

    // No row was written: the old one is the bytes it was.
    assert_eq!(
        engine_blob(&conn, "SELECT s FROM contacts WHERE id = 1").await?,
        old_bytes
    );
    assert_eq!(
        engine_rows(
            &conn,
            "SELECT sql FROM sqlite_turso_types WHERE name = 'telegram_t'"
        )
        .await?,
        [STORED_AFTER]
    );

    // The new mapping declares what the database now stores, and the old
    // one no longer does.
    assert_eq!(
        boxed_v2::Social::create_type_sql(),
        "CREATE TYPE telegram_t AS STRUCT(chat_id INT, handle TEXT, DROPPED, access_hash INT); \
         CREATE TYPE social AS UNION(telegram telegram_t, slack TEXT)"
    );
    verified(&conn, diesel::declared_types![boxed_v2::Social]).await?;
    let drift = drifted(&conn, diesel::declared_types![boxed_v1::Social]).await?;
    assert!(drift.contains("telegram_t"), "{drift}");

    // The old row through the new mapping: three values, the third of a
    // field that is dropped now, and no fourth.
    let old: boxed_v2::Social = contacts::table
        .select(contacts::s)
        .filter(contacts::id.eq(1))
        .first(&mut conn)
        .await?;
    assert_eq!(
        old,
        boxed_v2::Social::Telegram(Box::new(boxed_v2::Telegram {
            chat_id: 7,
            handle: "alice".into(),
            photo_id: (),
            access_hash: None,
        }))
    );

    // A new row through the new mapping, which the engine reads by name
    // and stores as its own `struct_pack` would.
    let bob = boxed_v2::Social::Telegram(Box::new(boxed_v2::Telegram {
        chat_id: 8,
        handle: "bob".into(),
        photo_id: (),
        access_hash: Some(42),
    }));
    diesel::insert_into(contacts::table)
        .values((contacts::id.eq(2), contacts::s.eq(bob.clone())))
        .execute(&mut conn)
        .await?;
    assert_eq!(
        rows_by_name(&conn).await?,
        ["1|telegram|7|alice|NULL", "2|telegram|8|bob|42"]
    );
    assert_eq!(
        engine_blob(&conn, "SELECT s FROM contacts WHERE id = 2").await?,
        engine_bytes(
            &conn,
            "union_value('telegram', struct_pack(8, 'bob', NULL, 42))"
        )
        .await?
    );
    let back: boxed_v2::Social = contacts::table
        .select(contacts::s)
        .filter(contacts::id.eq(2))
        .first(&mut conn)
        .await?;
    assert_eq!(back, bob);

    // The typed field path: the field after the tombstone is still found,
    // by its name, in rows of both ages.
    let hashes: Vec<Option<i64>> = contacts::table
        .order(contacts::id.asc())
        .select(
            contacts::s
                .extract(social::telegram::variant)
                .field(telegram::access_hash),
        )
        .load(&mut conn)
        .await?;
    assert_eq!(hashes, [None, Some(42)]);
    let ids: Vec<i64> = contacts::table
        .filter(
            contacts::s
                .extract(social::telegram::variant)
                .field(telegram::handle)
                .eq("alice"),
        )
        .select(contacts::id)
        .load(&mut conn)
        .await?;
    assert_eq!(ids, [1]);
    // Positions are the declaration's: the tombstone holds ordinal 2.
    {
        use diesel::turso::union::CompositeField;
        assert_eq!(<telegram::chat_id as CompositeField>::INDEX, 0);
        assert_eq!(<telegram::handle as CompositeField>::INDEX, 1);
        assert_eq!(<telegram::access_hash as CompositeField>::INDEX, 3);
    }
    assert_eq!(
        <boxed_v2::Telegram as UnionStructPayload>::FIELD_NAMES,
        ["chat_id", "handle", "", "access_hash"]
    );

    // `struct_set` fills the new field of the old row in place. There is no
    // DSL node for it; it is reached through `sql_query`, with binds.
    diesel::sql_query(
        "UPDATE contacts SET s = union_value('telegram', \
         struct_set(union_extract(s, 'telegram'), 'access_hash', ?)) WHERE id = ?",
    )
    .bind::<diesel::sql_types::BigInt, _>(41)
    .bind::<diesel::sql_types::BigInt, _>(1)
    .execute(&mut conn)
    .await?;
    let filled: boxed_v2::Social = contacts::table
        .select(contacts::s)
        .filter(contacts::id.eq(1))
        .first(&mut conn)
        .await?;
    assert_eq!(
        filled,
        boxed_v2::Social::Telegram(Box::new(boxed_v2::Telegram {
            chat_id: 7,
            handle: "alice".into(),
            photo_id: (),
            access_hash: Some(41),
        }))
    );

    // The old mapping reading a row of the new declaration: four values
    // where it knows three. Refused, not truncated.
    let err = boxed_v1::contacts::table
        .select(boxed_v1::contacts::s)
        .filter(boxed_v1::contacts::id.eq(2))
        .first::<boxed_v1::Social>(&mut conn)
        .await
        .expect_err("a build from before the ALTER TYPE must not read the row");
    // diesel reports the column; the decoder's own words are its source.
    assert!(
        format!("{err:?}").contains("FieldCount")
            && format!("{err:?}").contains("expected: 3, got: 4"),
        "{err:?}"
    );

    // The rendering used by diagnostics follows too.
    let bytes = engine_blob(&conn, "SELECT s FROM contacts WHERE id = 2").await?;
    assert_eq!(
        boxed_v2::Social::display_from_blob(&bytes).as_deref(),
        Some("{ type: telegram, chat_id: 8, handle: bob, access_hash: 42 }")
    );
    assert_eq!(
        boxed_v2::Social::display_from_blob(&old_bytes).as_deref(),
        Some("{ type: telegram, chat_id: 7, handle: alice, access_hash: null }")
    );
    assert_eq!(boxed_v1::Social::display_from_blob(&bytes), None);
    Ok(())
}

// ── 2. an inline struct variant ──────────────────────────────────────────

#[tokio::test(flavor = "current_thread")]
async fn an_inline_struct_variant_follows_its_struct_type() -> Result<()> {
    use inline_v2::{contacts, social};

    let mut conn = TursoConnection::establish(":memory:").await?;
    conn.batch_execute(&inline_v1::Social::create_type_sql())
        .await?;
    conn.batch_execute(TABLE).await?;

    diesel::insert_into(inline_v1::contacts::table)
        .values((
            inline_v1::contacts::id.eq(1),
            inline_v1::contacts::s.eq(inline_v1::Social::Telegram {
                chat_id: 7,
                username: "alice".into(),
                photo_id: Some("p1".into()),
            }),
        ))
        .execute(&mut conn)
        .await?;

    conn.batch_execute(ALTERS).await?;

    assert_eq!(
        inline_v2::Social::create_type_sql(),
        boxed_v2::Social::create_type_sql(),
        "the inline and the boxed mapping declare one type"
    );
    verified(&conn, diesel::declared_types![inline_v2::Social]).await?;
    let drift = drifted(&conn, diesel::declared_types![inline_v1::Social]).await?;
    assert!(drift.contains("telegram_t"), "{drift}");

    let old: inline_v2::Social = contacts::table
        .select(contacts::s)
        .filter(contacts::id.eq(1))
        .first(&mut conn)
        .await?;
    assert_eq!(
        old,
        inline_v2::Social::Telegram {
            chat_id: 7,
            handle: "alice".into(),
            photo_id: (),
            access_hash: None,
        }
    );

    let bob = inline_v2::Social::Telegram {
        chat_id: 8,
        handle: "bob".into(),
        photo_id: (),
        access_hash: Some(42),
    };
    diesel::insert_into(contacts::table)
        .values((contacts::id.eq(2), contacts::s.eq(bob.clone())))
        .execute(&mut conn)
        .await?;
    assert_eq!(
        rows_by_name(&conn).await?,
        ["1|telegram|7|alice|NULL", "2|telegram|8|bob|42"]
    );
    let stored = engine_blob(&conn, "SELECT s FROM contacts WHERE id = 2").await?;
    assert_eq!(
        stored,
        engine_bytes(
            &conn,
            "union_value('telegram', struct_pack(8, 'bob', NULL, 42))"
        )
        .await?
    );
    // Boxing moves no byte, with a tombstone as without one.
    assert_eq!(
        stored,
        encode(&boxed_v2::Social::Telegram(Box::new(boxed_v2::Telegram {
            chat_id: 8,
            handle: "bob".into(),
            photo_id: (),
            access_hash: Some(42),
        })))?
    );
    let back: inline_v2::Social = contacts::table
        .select(contacts::s)
        .filter(contacts::id.eq(2))
        .first(&mut conn)
        .await?;
    assert_eq!(back, bob);

    // The field identifiers: none for the tombstone, true positions for
    // the rest.
    let hashes: Vec<Option<i64>> = contacts::table
        .order(contacts::id.asc())
        .select(
            contacts::s
                .extract(social::telegram::variant)
                .field(social::telegram::access_hash),
        )
        .load(&mut conn)
        .await?;
    assert_eq!(hashes, [None, Some(42)]);
    {
        use diesel::turso::union::CompositeField;
        assert_eq!(<social::telegram::handle as CompositeField>::INDEX, 1);
        assert_eq!(<social::telegram::access_hash as CompositeField>::INDEX, 3);
    }
    assert_eq!(
        inline_v2::Social::variant_fields(),
        &[&["chat_id", "handle", "", "access_hash"][..], &[][..]]
    );

    diesel::sql_query(
        "UPDATE contacts SET s = union_value('telegram', \
         struct_set(union_extract(s, 'telegram'), 'access_hash', ?)) WHERE id = ?",
    )
    .bind::<diesel::sql_types::BigInt, _>(41)
    .bind::<diesel::sql_types::BigInt, _>(1)
    .execute(&mut conn)
    .await?;
    let filled: inline_v2::Social = contacts::table
        .select(contacts::s)
        .filter(contacts::id.eq(1))
        .first(&mut conn)
        .await?;
    assert_eq!(
        filled,
        inline_v2::Social::Telegram {
            chat_id: 7,
            handle: "alice".into(),
            photo_id: (),
            access_hash: Some(41),
        }
    );

    let err = inline_v1::contacts::table
        .select(inline_v1::contacts::s)
        .filter(inline_v1::contacts::id.eq(2))
        .first::<inline_v1::Social>(&mut conn)
        .await
        .expect_err("a build from before the ALTER TYPE must not read the row");
    // diesel reports the column; the decoder's own words are its source.
    assert!(
        format!("{err:?}").contains("FieldCount")
            && format!("{err:?}").contains("expected: 3, got: 4"),
        "{err:?}"
    );

    assert_eq!(
        inline_v2::Social::display_from_blob(&stored).as_deref(),
        Some("{ type: telegram, chat_id: 8, handle: bob, access_hash: 42 }")
    );
    Ok(())
}

// ── 3. a label ───────────────────────────────────────────────────────────

/// `ALTER FIELD … TYPE` changes what a field is *called* a type of, and
/// nothing stored. It is how a declaration that shipped with another
/// spelling of the same storage class is brought into line with the derive
/// — which the declaration check otherwise reports forever.
#[tokio::test(flavor = "current_thread")]
async fn a_relabelled_field_stops_being_drift() -> Result<()> {
    let mut conn = TursoConnection::establish(":memory:").await?;
    conn.batch_execute(
        "CREATE TYPE telegram_t AS STRUCT(chat_id INTEGER, username TEXT, photo_id TEXT);
         CREATE TYPE social AS UNION(telegram telegram_t, slack TEXT);",
    )
    .await?;
    conn.batch_execute(TABLE).await?;
    let alice = inline_v1::Social::Telegram {
        chat_id: 7,
        username: "alice".into(),
        photo_id: None,
    };
    diesel::insert_into(inline_v1::contacts::table)
        .values((
            inline_v1::contacts::id.eq(1),
            inline_v1::contacts::s.eq(alice.clone()),
        ))
        .execute(&mut conn)
        .await?;

    // `INTEGER` where the derive says `INT`: the same storage, and drift.
    let drift = drifted(&conn, diesel::declared_types![inline_v1::Social]).await?;
    assert!(drift.contains("chat_id integer"), "{drift}");

    conn.batch_execute("ALTER TYPE telegram_t ALTER FIELD chat_id TYPE INT")
        .await?;
    verified(&conn, diesel::declared_types![inline_v1::Social]).await?;
    verified(&conn, diesel::declared_types![boxed_v1::Social]).await?;

    let back: inline_v1::Social = inline_v1::contacts::table
        .select(inline_v1::contacts::s)
        .first(&mut conn)
        .await?;
    assert_eq!(back, alice);
    Ok(())
}

// ── 4. what is still drift ───────────────────────────────────────────────

/// The declaration check after an `ALTER TYPE`, against the real catalog:
/// equal for the mapping that follows it, and drift for each way a mapping
/// can fail to.
#[tokio::test(flavor = "current_thread")]
async fn a_mapping_that_does_not_follow_the_type_is_drift() -> Result<()> {
    let mut conn = TursoConnection::establish(":memory:").await?;
    conn.batch_execute(&boxed_v1::Social::create_type_sql())
        .await?;
    conn.batch_execute(ALTERS).await?;

    verified(&conn, diesel::declared_types![boxed_v2::Social]).await?;
    verified(&conn, diesel::declared_types![inline_v2::Social]).await?;

    type Ddl = fn() -> String;
    fn declared(ddl: Ddl) -> [DeclaredType; 1] {
        [DeclaredType {
            rust_type: "Handwritten",
            ddl,
        }]
    }
    let wrong: [(&str, Ddl); 8] = [
        ("the added field is missing", || {
            "CREATE TYPE telegram_t AS STRUCT(chat_id INT, handle TEXT, DROPPED)".into()
        }),
        ("the added field has another label", || {
            "CREATE TYPE telegram_t AS STRUCT(chat_id INT, handle TEXT, DROPPED, access_hash TEXT)"
                .into()
        }),
        ("the renamed field has its old name", || {
            "CREATE TYPE telegram_t AS STRUCT(chat_id INT, username TEXT, DROPPED, access_hash INT)"
                .into()
        }),
        ("two fields are in the other order", || {
            "CREATE TYPE telegram_t AS STRUCT(handle TEXT, chat_id INT, DROPPED, access_hash INT)"
                .into()
        }),
        ("the dropped field is still a field", || {
            "CREATE TYPE telegram_t AS STRUCT(chat_id INT, handle TEXT, photo_id TEXT, access_hash INT)"
                .into()
        }),
        ("the tombstone is left out", || {
            "CREATE TYPE telegram_t AS STRUCT(chat_id INT, handle TEXT, access_hash INT)".into()
        }),
        ("the tombstone is one position early", || {
            "CREATE TYPE telegram_t AS STRUCT(chat_id INT, DROPPED, handle TEXT, access_hash INT)"
                .into()
        }),
        ("the tombstone is one position late", || {
            "CREATE TYPE telegram_t AS STRUCT(chat_id INT, handle TEXT, access_hash INT, DROPPED)"
                .into()
        }),
    ];
    for (what, ddl) in wrong {
        let drift = drifted(&conn, &declared(ddl))
            .await
            .map_err(|e| anyhow::anyhow!("{what}: {e}"))?;
        assert!(drift.contains("telegram_t"), "{what}: {drift}");
    }
    Ok(())
}

// ── 5. the tombstone, wherever it is ─────────────────────────────────────

/// A struct with its first, its middle and its last field dropped, as
/// inline variants.
#[derive(Debug, PartialEq, Clone, DeriveUnionSchema)]
#[union(name = "tomb")]
pub enum Tomb {
    #[union(struct_type = "tomb_front")]
    Front {
        #[union(dropped)]
        a: (),
        b: i64,
        c: Option<String>,
    },
    #[union(struct_type = "tomb_middle")]
    Middle {
        a: i64,
        #[union(dropped)]
        b: (),
        c: Option<String>,
    },
    #[union(struct_type = "tomb_back")]
    Back {
        a: i64,
        b: Option<String>,
        #[union(dropped)]
        c: (),
    },
}

#[derive(Debug, PartialEq, Clone, DeriveUnionStructPayload)]
pub struct TombFront {
    #[union(dropped)]
    pub a: (),
    pub b: i64,
    pub c: Option<String>,
}

#[derive(Debug, PartialEq, Clone, DeriveUnionStructPayload)]
pub struct TombMiddle {
    pub a: i64,
    #[union(dropped)]
    pub b: (),
    pub c: Option<String>,
}

#[derive(Debug, PartialEq, Clone, DeriveUnionStructPayload)]
pub struct TombBack {
    pub a: i64,
    pub b: Option<String>,
    #[union(dropped)]
    pub c: (),
}

/// The same three, as boxed payloads.
#[derive(Debug, PartialEq, Clone, DeriveUnionSchema)]
#[union(name = "tomb")]
pub enum BoxedTomb {
    #[union(boxed, struct_type = "tomb_front")]
    Front(Box<TombFront>),
    #[union(boxed, struct_type = "tomb_middle")]
    Middle(Box<TombMiddle>),
    #[union(boxed, struct_type = "tomb_back")]
    Back(Box<TombBack>),
}

/// Rows written by the engine before the fields were dropped (1–3), and
/// after (4–7): the positions hold a value, a NULL, or — for the last
/// field — nothing at all.
async fn tomb_database() -> Result<TursoConnection> {
    let mut conn = TursoConnection::establish(":memory:").await?;
    conn.batch_execute(
        "CREATE TYPE tomb_front AS STRUCT(a TEXT, b INT, c TEXT);
         CREATE TYPE tomb_middle AS STRUCT(a INT, b TEXT, c TEXT);
         CREATE TYPE tomb_back AS STRUCT(a INT, b TEXT, c TEXT);
         CREATE TYPE tomb AS UNION(front tomb_front, middle tomb_middle, back tomb_back);
         CREATE TABLE t(id INTEGER PRIMARY KEY, v tomb) STRICT;
         INSERT INTO t VALUES (1, union_value('front', struct_pack('old', 1, 'x')));
         INSERT INTO t VALUES (2, union_value('middle', struct_pack(2, 'old', 'y')));
         INSERT INTO t VALUES (3, union_value('back', struct_pack(3, 'z', 'old')));
         ALTER TYPE tomb_front DROP FIELD a;
         ALTER TYPE tomb_middle DROP FIELD b;
         ALTER TYPE tomb_back DROP FIELD c;
         INSERT INTO t VALUES (4, union_value('front', struct_pack(NULL, 4, 'n')));
         INSERT INTO t VALUES (5, union_value('middle', struct_pack(5, NULL, NULL)));
         INSERT INTO t VALUES (6, union_value('back', struct_pack(6, 'n', NULL)));
         INSERT INTO t VALUES (7, union_value('back', struct_pack(7, 'short')));",
    )
    .await?;
    Ok(conn)
}

/// Rows 1–7 decode to `expected`, and the rows the engine wrote after the
/// drop with a NULL at the tombstone (4–6) are byte for byte what the
/// derive writes for the same value.
async fn tombstones_hold_their_positions<T>(types: &[DeclaredType], expected: [T; 7]) -> Result<()>
where
    T: UnionSchema + PartialEq + std::fmt::Debug,
{
    let conn = tomb_database().await?;
    verified(&conn, types).await?;
    for (index, value) in expected.iter().enumerate() {
        let id = index + 1;
        let stored = engine_blob(&conn, &format!("SELECT v FROM t WHERE id = {id}")).await?;
        let decoded: T = decode(&stored).map_err(|e| anyhow::anyhow!("row {id}: {e}"))?;
        assert_eq!(&decoded, value, "row {id}");
        if (4..=6).contains(&id) {
            assert_eq!(encode(value)?, stored, "row {id}");
        }
    }
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn a_tombstone_holds_any_position_of_an_inline_variant() -> Result<()> {
    assert_eq!(
        Tomb::create_type_sql(),
        "CREATE TYPE tomb_front AS STRUCT(DROPPED, b INT, c TEXT); \
         CREATE TYPE tomb_middle AS STRUCT(a INT, DROPPED, c TEXT); \
         CREATE TYPE tomb_back AS STRUCT(a INT, b TEXT, DROPPED); \
         CREATE TYPE tomb AS UNION(front tomb_front, middle tomb_middle, back tomb_back)"
    );
    tombstones_hold_their_positions(
        diesel::declared_types![Tomb],
        [
            Tomb::Front {
                a: (),
                b: 1,
                c: Some("x".into()),
            },
            Tomb::Middle {
                a: 2,
                b: (),
                c: Some("y".into()),
            },
            Tomb::Back {
                a: 3,
                b: Some("z".into()),
                c: (),
            },
            Tomb::Front {
                a: (),
                b: 4,
                c: Some("n".into()),
            },
            Tomb::Middle {
                a: 5,
                b: (),
                c: None,
            },
            Tomb::Back {
                a: 6,
                b: Some("n".into()),
                c: (),
            },
            Tomb::Back {
                a: 7,
                b: Some("short".into()),
                c: (),
            },
        ],
    )
    .await
}

#[tokio::test(flavor = "current_thread")]
async fn a_tombstone_holds_any_position_of_a_boxed_payload() -> Result<()> {
    assert_eq!(BoxedTomb::create_type_sql(), Tomb::create_type_sql());
    assert_eq!(BoxedTomb::variant_fields(), Tomb::variant_fields());
    assert_eq!(
        Tomb::variant_fields(),
        &[
            &["", "b", "c"][..],
            &["a", "", "c"][..],
            &["a", "b", ""][..]
        ]
    );
    let first = |b, c: Option<&str>| {
        BoxedTomb::Front(Box::new(TombFront {
            a: (),
            b,
            c: c.map(Into::into),
        }))
    };
    let middle = |a, c: Option<&str>| {
        BoxedTomb::Middle(Box::new(TombMiddle {
            a,
            b: (),
            c: c.map(Into::into),
        }))
    };
    let last = |a, b: Option<&str>| {
        BoxedTomb::Back(Box::new(TombBack {
            a,
            b: b.map(Into::into),
            c: (),
        }))
    };
    tombstones_hold_their_positions(
        diesel::declared_types![BoxedTomb],
        [
            first(1, Some("x")),
            middle(2, Some("y")),
            last(3, Some("z")),
            first(4, Some("n")),
            middle(5, None),
            last(6, Some("n")),
            last(7, Some("short")),
        ],
    )
    .await
}

// ── 6. the two edges of the length rule ──────────────────────────────────

/// A struct whose second field is not an `Option`, inline and as a payload.
#[derive(Debug, PartialEq, Clone, DeriveUnionSchema)]
#[union(name = "pair")]
pub enum Pair {
    #[union(struct_type = "pair_t")]
    Inline { a: i64, b: i64 },
    #[union(boxed, struct_type = "pair_t")]
    Boxed(Box<PairPayload>),
}

#[derive(Debug, PartialEq, Clone, DeriveUnionStructPayload)]
pub struct PairPayload {
    pub a: i64,
    pub b: i64,
}

fn pair_blob(tag: u8, values: &[turso::Value]) -> Vec<u8> {
    wire::encode_union(tag, turso::Value::Blob(wire::encode_record(values)))
}

/// A field added without `Option` cannot take the NULL an old row has for
/// it. That is an error which names the field — the rule "a new field is an
/// `Option`" stated by the decoder, at the first old row.
#[test]
fn a_missing_field_that_is_not_an_option_is_an_error_naming_it() {
    for (tag, variant) in [(0u8, "inline"), (1, "PairPayload")] {
        let err = decode::<Pair>(&pair_blob(tag, &[turso::Value::Integer(1)]))
            .expect_err("b is not an Option");
        assert!(
            matches!(&err, DecodeError::Field { field: "b", .. }),
            "{variant}: {err}"
        );
        assert!(err.to_string().contains(&format!("{variant}.b")), "{err}");

        // An empty record is short by every field, and the first is named.
        let err = decode::<Pair>(&pair_blob(tag, &[])).expect_err("a is not an Option");
        assert!(
            matches!(&err, DecodeError::Field { field: "a", .. }),
            "{variant}: {err}"
        );
    }
}

/// More values than the type declares is a record of a declaration this
/// build has not seen. Both paths refuse it with the counts.
#[test]
fn a_record_longer_than_the_type_is_refused() {
    let three = [
        turso::Value::Integer(1),
        turso::Value::Integer(2),
        turso::Value::Null,
    ];
    for tag in [0u8, 1] {
        let err = decode::<Pair>(&pair_blob(tag, &three)).expect_err("three values, two fields");
        assert!(
            matches!(
                &err,
                DecodeError::FieldCount {
                    expected: 2,
                    got: 3,
                    ..
                }
            ),
            "{err}"
        );
    }
    // And exactly as many decodes as it always did.
    for tag in [0u8, 1] {
        let value: Pair = decode(&pair_blob(
            tag,
            &[turso::Value::Integer(1), turso::Value::Integer(2)],
        ))
        .expect("two values, two fields");
        assert_eq!(encode(&value).unwrap(), pair_blob(tag, &three[..2]));
    }
}

// ── 7. migration text, replayed ──────────────────────────────────────────

/// A golden test reads a database's declarations off its migrations rather
/// than off a database. Once a migration changes a type in place, that
/// means replaying the `ALTER TYPE` statements over the `CREATE TYPE` ones
/// — and the replay is only worth having if it ends where the engine does.
/// So: the same scripts, run and replayed, compared member by member.
#[tokio::test(flavor = "current_thread")]
async fn replayed_migrations_declare_what_the_engine_stores() -> Result<()> {
    use diesel::turso::union::{check_declarations, declared_after, parse_create_types};

    let scripts = [
        "CREATE TYPE telegram_t AS STRUCT(chat_id INTEGER, username TEXT, photo_id TEXT);
         CREATE TYPE social AS UNION(telegram telegram_t, slack TEXT);",
        ALTERS,
        "ALTER TYPE telegram_t ALTER FIELD chat_id TYPE INT;
         ALTER TYPE social ADD VARIANT signal INT;
         ALTER TYPE social ADD VARIANT IF NOT EXISTS signal INT;
         ALTER TYPE telegram_t ADD FIELD IF NOT EXISTS access_hash INT;
         ALTER TYPE telegram_t DROP FIELD IF EXISTS photo_id;
         ALTER TYPE telegram_t ADD FIELD photo_id TEXT;",
    ];
    let mut conn = TursoConnection::establish(":memory:").await?;
    for script in scripts {
        conn.batch_execute(script).await?;
    }

    let replayed = declared_after(scripts);
    let stored = engine_rows(
        &conn,
        "SELECT sql FROM sqlite_turso_types WHERE name IN ('telegram_t', 'social') ORDER BY name",
    )
    .await?;
    assert_eq!(
        stored,
        [
            "CREATE TYPE social AS UNION (telegram telegram_t, slack TEXT, signal INT)",
            "CREATE TYPE telegram_t AS STRUCT (chat_id INT, handle TEXT, DROPPED, \
             access_hash INT, photo_id TEXT)",
        ]
    );
    for sql in &stored {
        let drift = check_declarations(sql, &replayed);
        assert!(drift.is_empty(), "{drift}");
        let decl = &parse_create_types(sql)[0];
        assert_eq!(replayed[&decl.name], *decl);
    }
    Ok(())
}
