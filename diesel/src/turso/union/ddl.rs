//! Reading `CREATE TYPE … AS STRUCT/UNION(…)` back out of SQL text, so a
//! declaration can be compared against the one `#[derive(UnionSchema)]`
//! emits.
//!
//! # Why a parser rather than a string compare
//!
//! Three places spell the same layout and all three are load-bearing: the
//! Rust enum, the `CREATE TYPE` in a migration, and the declaration Turso
//! kept when that migration ran (readable back from the
//! `sqlite_turso_types` vtab). None of the three agrees on formatting.
//! Migrations column-align their member lists and carry `--` comments;
//! Turso re-renders the statement from its own AST when it hands it back
//! (it is *not* the verbatim text, whatever `TypeDef.sql`'s comment says);
//! the derive emits one line with single spaces. Comparing the strings
//! would report drift on every type. Comparing member-by-member reports it
//! on exactly the ones that differ, and can say which member.
//!
//! What a comparison is allowed to ignore is therefore whitespace,
//! comments, and identifier case — Turso lowercases type-registry keys, so
//! case never survives a round trip anyway. What it must not ignore is
//! member *order*: tag indices and struct field positions are positional
//! on the wire, so two declarations that differ only in the order of two
//! same-typed members describe databases that decode each other's rows
//! into the wrong fields. That is the failure this module exists to make
//! loud, and it is why [`TypeDecl::members`] is a `Vec` and not a map.

use alloc::collections::BTreeMap;
use alloc::fmt;

/// Which flavour of composite a `CREATE TYPE` declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeKind {
    /// `CREATE TYPE … AS STRUCT(…)` — a fixed, ordered field list.
    Struct,
    /// `CREATE TYPE … AS UNION(…)` — a tagged choice, where a member's
    /// position is its wire tag.
    Union,
}

impl TypeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Struct => "STRUCT",
            Self::Union => "UNION",
        }
    }
}

/// One parsed `CREATE TYPE <name> AS STRUCT|UNION(<members>)`.
///
/// `members` are `(name, type)` pairs in declaration order — for a UNION
/// the position *is* the wire tag, for a STRUCT it is the field index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeDecl {
    /// The declared type's name, as written in the DDL.
    pub name: String,
    /// Whether it was declared as a STRUCT or a UNION.
    pub kind: TypeKind,
    /// `(member name, member type)` in declaration order. Order is the
    /// payload, not presentation — see the module docs.
    ///
    /// The position of a field that `ALTER TYPE … DROP FIELD` dropped is
    /// the member `("DROPPED", "")`: the word Turso writes there, and no
    /// type. It counts like any other member, so a tombstone at another
    /// ordinal, or a live field where the other side has a tombstone, is
    /// drift.
    pub members: Vec<(String, String)>,
}

impl TypeDecl {
    /// The comparison key: everything lowercased, one space per gap. Two
    /// declarations describing the same layout produce the same string
    /// however they were written.
    pub fn canonical(&self) -> String {
        let members = self
            .members
            .iter()
            .map(|(n, t)| {
                if t.is_empty() {
                    n.to_lowercase()
                } else {
                    format!("{} {}", n.to_lowercase(), t.to_lowercase())
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "CREATE TYPE {} AS {}({})",
            self.name.to_lowercase(),
            self.kind.as_str(),
            members
        )
    }
}

impl fmt::Display for TypeDecl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

/// Every `CREATE TYPE … AS STRUCT/UNION(…)` in `sql`, in the order they
/// appear.
///
/// Anything else that starts `CREATE TYPE` is skipped rather than being an
/// error, because Turso's own built-ins are domains
/// (`CREATE TYPE bigint(value integer) BASE integer`) and the vtab hands
/// them back alongside ours. A domain declares no internal layout, so
/// there is nothing here to compare.
pub fn parse_create_types(sql: &str) -> Vec<TypeDecl> {
    let sql = strip_comments(sql);
    let bytes: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut cursor_start = 0usize;

    while let Some(i) = find_word(&bytes, cursor_start, "create") {
        cursor_start = i;
        if let Some(decl) = read_create_type(&bytes, i) {
            out.push(decl);
        }
    }
    out
}

/// The composite declared by the `CREATE` whose keyword ends at `i`, or
/// `None` when the statement is a `CREATE` of anything else.
fn read_create_type(bytes: &[char], i: usize) -> Option<TypeDecl> {
    let after_type = expect_word(bytes, i, "type")?;
    let (name, after_name) = read_ident(bytes, after_type)?;
    // A domain spells its parameter list right after the name; skip
    // it so the `AS` check below sees the real shape.
    let mut cursor = skip_ws(bytes, after_name);
    if bytes.get(cursor) == Some(&'(') {
        let (_, after_params) = read_paren_group(bytes, cursor)?;
        cursor = after_params;
    }
    // Without `AS` it is a domain (`BASE …`), not a composite.
    let after_as = expect_word(bytes, cursor, "as")?;
    let (kind_word, after_kind) = read_ident(bytes, after_as)?;
    let kind = match kind_word.to_lowercase().as_str() {
        "struct" => TypeKind::Struct,
        "union" => TypeKind::Union,
        _ => return None,
    };
    let cursor = skip_ws(bytes, after_kind);
    let (body, _) = read_paren_group(bytes, cursor)?;
    Some(TypeDecl {
        name,
        kind,
        members: split_members(&body),
    })
}

/// The composite types a sequence of SQL scripts leaves declared: every
/// `CREATE TYPE … AS STRUCT/UNION(…)`, with every `ALTER TYPE` after it
/// applied, in the order the scripts and their statements run.
///
/// This is what a database holds after its migrations, read off their
/// text. [`parse_create_types`] alone stops being that the day a migration
/// changes a type in place instead of rebuilding it under a new name:
///
/// * `ALTER TYPE u ADD VARIANT [IF NOT EXISTS] tag type` appends a member
///   to a UNION;
/// * `ALTER TYPE s ADD FIELD [IF NOT EXISTS] f type` appends one to a
///   STRUCT;
/// * `ALTER TYPE s DROP FIELD [IF EXISTS] f` puts `DROPPED` where the field
///   was, as Turso does — the position stays, see [`TypeDecl::members`];
/// * `ALTER TYPE s RENAME FIELD a TO b` and `ALTER TYPE s ALTER FIELD f TYPE
///   t` replace a member's name and its type.
///
/// A later `CREATE TYPE` of a name replaces the earlier one, as
/// [`index_by_name`] has it. An `ALTER TYPE` that names a type or a field
/// no script declared changes nothing: Turso refuses such a statement, so
/// a migration that has one never ran, and the place to report it is the
/// comparison against the derive, which then finds the old declaration.
pub fn declared_after<'a>(
    scripts: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<String, TypeDecl> {
    let mut types = BTreeMap::new();
    for script in scripts {
        let sql = strip_comments(script);
        let bytes: Vec<char> = sql.chars().collect();
        let mut cursor = 0usize;
        loop {
            let create = find_word(&bytes, cursor, "create");
            let alter = find_word(&bytes, cursor, "alter");
            match (create, alter) {
                (Some(c), a) if a.is_none_or(|a| c < a) => {
                    cursor = c;
                    if let Some(decl) = read_create_type(&bytes, c) {
                        let _ = types.insert(decl.name.to_lowercase(), decl);
                    }
                }
                (_, Some(a)) => {
                    cursor = a;
                    apply_alter_type(&bytes, a, &mut types);
                }
                (_, None) => break,
            }
        }
    }
    types
}

/// Apply the `ALTER` whose keyword ends at `i` to `types`, when it is an
/// `ALTER TYPE` of a composite that changes its members.
fn apply_alter_type(
    bytes: &[char],
    i: usize,
    types: &mut BTreeMap<String, TypeDecl>,
) -> Option<()> {
    let after_type = expect_word(bytes, i, "type")?;
    let (name, after_name) = read_ident(bytes, after_type)?;
    let decl = types.get_mut(&name.to_lowercase())?;
    let (verb, after_verb) = read_ident(bytes, after_name)?;
    let (object, after_object) = read_ident(bytes, after_verb)?;
    let verb = verb.to_lowercase();
    let object = object.to_lowercase();
    let wanted = match object.as_str() {
        "field" => TypeKind::Struct,
        "variant" if verb == "add" => TypeKind::Union,
        _ => return None,
    };
    if decl.kind != wanted {
        return None;
    }
    let position = |decl: &TypeDecl, member: &str| {
        decl.members
            .iter()
            .position(|(n, t)| !(n == "DROPPED" && t.is_empty()) && same_member(n, member))
    };
    match verb.as_str() {
        "add" => {
            let (cursor, if_not_exists) =
                match expect_words(bytes, after_object, &["if", "not", "exists"]) {
                    Some(after) => (after, true),
                    None => (after_object, false),
                };
            let (member, after_member) = read_member_name(bytes, cursor)?;
            let ty = read_type_words(bytes, after_member);
            if ty.is_empty() || (if_not_exists && position(decl, &member).is_some()) {
                return None;
            }
            decl.members.push((member, ty));
        }
        "drop" => {
            let cursor =
                expect_words(bytes, after_object, &["if", "exists"]).unwrap_or(after_object);
            let (member, _) = read_member_name(bytes, cursor)?;
            let at = position(decl, &member)?;
            decl.members[at] = ("DROPPED".to_string(), String::new());
        }
        "rename" => {
            let (from, after_from) = read_member_name(bytes, after_object)?;
            let after_to = expect_word(bytes, after_from, "to")?;
            let (to, _) = read_member_name(bytes, after_to)?;
            let at = position(decl, &from)?;
            decl.members[at].0 = to;
        }
        "alter" => {
            let (member, after_member) = read_member_name(bytes, after_object)?;
            let after_type = expect_word(bytes, after_member, "type")?;
            let ty = read_type_words(bytes, after_type);
            let at = position(decl, &member)?;
            if ty.is_empty() {
                return None;
            }
            decl.members[at].1 = ty;
        }
        _ => return None,
    }
    Some(())
}

/// Whether two spellings name one member: case does not count, and neither
/// do the quotes Turso puts around a name it has to quote.
fn same_member(a: &str, b: &str) -> bool {
    let bare = |name: &str| name.trim_matches('"').to_lowercase();
    bare(a) == bare(b)
}

/// Consume `words` in order, or nothing.
fn expect_words(chars: &[char], i: usize, words: &[&str]) -> Option<usize> {
    words
        .iter()
        .try_fold(i, |cursor, word| expect_word(chars, cursor, word))
}

/// A member name at `i`: an identifier, or a double-quoted name, which
/// keeps its quotes as it does in a member list.
fn read_member_name(chars: &[char], i: usize) -> Option<(String, usize)> {
    let start = skip_ws(chars, i);
    if chars.get(start) != Some(&'"') {
        return read_ident(chars, start);
    }
    let close = (start + 1..chars.len()).find(|&at| chars[at] == '"')?;
    Some((chars[start..=close].iter().collect(), close + 1))
}

/// The type a statement names from `i` to its end, one space per gap.
fn read_type_words(chars: &[char], i: usize) -> String {
    let end = (i..chars.len())
        .find(|&at| chars[at] == ';')
        .unwrap_or(chars.len());
    let text: String = chars[i..end].iter().collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Index the declarations by lowercased name, which is how both sides of
/// every comparison look one up.
pub fn index_by_name(decls: impl IntoIterator<Item = TypeDecl>) -> BTreeMap<String, TypeDecl> {
    decls
        .into_iter()
        .map(|d| (d.name.to_lowercase(), d))
        .collect()
}

/// What a comparison found. Empty means the two sides agree.
#[derive(Debug, Default, Clone)]
pub struct DeclarationDrift {
    /// Types the derive declares that the other side has never heard of.
    pub missing: Vec<String>,
    /// `(type name, what the derive says, what the other side says)`.
    pub differs: Vec<(String, String, String)>,
}

impl DeclarationDrift {
    /// No drift: every declared type was found and every one agreed.
    pub fn is_empty(&self) -> bool {
        self.missing.is_empty() && self.differs.is_empty()
    }
}

impl fmt::Display for DeclarationDrift {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for name in &self.missing {
            writeln!(f, "  {name}: not declared")?;
        }
        for (name, derived, stored) in &self.differs {
            writeln!(f, "  {name}:")?;
            writeln!(f, "    derive: {derived}")?;
            writeln!(f, "    stored: {stored}")?;
        }
        Ok(())
    }
}

impl core::error::Error for DeclarationDrift {}

/// Check every `CREATE TYPE` a derive emits against declarations from
/// somewhere else.
///
/// One-directional on purpose. `stored` legitimately holds types the
/// derive knows nothing about — every superseded `social_id_v5`, every
/// Turso built-in domain — and flagging those would make the check
/// useless. What matters is that each type the Rust side *will bind
/// against* is declared, and declared with the layout the Rust side
/// encodes.
pub fn check_declarations(
    derived_ddl: &str,
    stored: &BTreeMap<String, TypeDecl>,
) -> DeclarationDrift {
    let mut drift = DeclarationDrift::default();
    for decl in parse_create_types(derived_ddl) {
        match stored.get(&decl.name.to_lowercase()) {
            None => drift.missing.push(decl.name.clone()),
            Some(found) if found.canonical() != decl.canonical() => {
                drift
                    .differs
                    .push((decl.name.clone(), decl.canonical(), found.canonical()));
            }
            Some(_) => {}
        }
    }
    drift
}

// -- scanning helpers --------------------------------------------------------

/// Blank out `--` line comments, leaving string literals alone. Migration
/// text carries both, and a `--` inside a quoted string is data.
fn strip_comments(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_string = !in_string;
                out.push(c);
            }
            '-' if !in_string && chars.peek() == Some(&'-') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// The position just past the next case-insensitive occurrence of `word`
/// as a whole identifier, at or after `from`.
fn find_word(chars: &[char], from: usize, word: &str) -> Option<usize> {
    let needle: Vec<char> = word.chars().collect();
    let mut i = from;
    while i + needle.len() <= chars.len() {
        let matches = chars[i..i + needle.len()]
            .iter()
            .zip(&needle)
            .all(|(a, b)| a.eq_ignore_ascii_case(b));
        let preceded_by_ident = i > 0 && is_ident_char(chars[i - 1]);
        let followed_by_ident = chars
            .get(i + needle.len())
            .is_some_and(|c| is_ident_char(*c));
        if matches && !preceded_by_ident && !followed_by_ident {
            return Some(i + needle.len());
        }
        i += 1;
    }
    None
}

fn skip_ws(chars: &[char], mut i: usize) -> usize {
    while chars.get(i).is_some_and(|c| c.is_whitespace()) {
        i += 1;
    }
    i
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Consume `word` (case-insensitively) at `i`, returning the position
/// after it, or `None` if something else is there.
fn expect_word(chars: &[char], i: usize, word: &str) -> Option<usize> {
    let start = skip_ws(chars, i);
    let (found, after) = read_ident(chars, start)?;
    found.eq_ignore_ascii_case(word).then_some(after)
}

fn read_ident(chars: &[char], i: usize) -> Option<(String, usize)> {
    let start = skip_ws(chars, i);
    let mut end = start;
    while chars.get(end).is_some_and(|c| is_ident_char(*c)) {
        end += 1;
    }
    (end > start).then(|| (chars[start..end].iter().collect(), end))
}

/// Read a balanced `(...)` group starting at `i`, returning its inner text
/// and the position after the closing paren.
fn read_paren_group(chars: &[char], i: usize) -> Option<(String, usize)> {
    let start = skip_ws(chars, i);
    if chars.get(start) != Some(&'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut end = start;
    while let Some(&c) = chars.get(end) {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    let body: String = chars[start + 1..end].iter().collect();
                    return Some((body, end + 1));
                }
            }
            _ => {}
        }
        end += 1;
    }
    None
}

/// Split a member list on top-level commas, then each member on its first
/// whitespace run: `"  telegram_user   INT "` → `("telegram_user", "INT")`.
///
/// A quoted member name keeps its quotes, which is right: Turso quotes any
/// name it would not lex back as a plain identifier and the quotes are then
/// part of the name (see `diesel_derives`' `stored_name`), so `"first" INT`
/// has to compare equal to the derive's `"first" INT` and unequal to a
/// migration's bare `first INT`. The one shape this would get wrong is a
/// quoted name containing whitespace, which would split inside the quotes —
/// unreachable from the derive, whose names are Rust identifiers.
fn split_members(body: &str) -> Vec<(String, String)> {
    let mut members = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    for c in body.chars() {
        match c {
            '(' => {
                depth += 1;
                current.push(c);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                current.push(c);
            }
            ',' if depth == 0 => {
                push_member(&mut members, &current);
                current.clear();
            }
            _ => current.push(c),
        }
    }
    push_member(&mut members, &current);
    members
}

fn push_member(members: &mut Vec<(String, String)>, raw: &str) {
    let raw = raw.trim();
    if raw.is_empty() {
        return;
    }
    match raw.split_once(char::is_whitespace) {
        Some((name, ty)) => members.push((
            name.to_string(),
            ty.split_whitespace().collect::<Vec<_>>().join(" "),
        )),
        // A member with no type is `DROPPED`, the position of a dropped
        // field of a STRUCT, or it is malformed SQL. Either way it is
        // carried through with an empty type: the position counts, and
        // dropping the member would shift every later ordinal.
        None => members.push((raw.to_string(), String::new())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_shapes_migrations_actually_write() {
        let decls = parse_create_types(
            "-- a comment mentioning CREATE TYPE nothing\n\
             CREATE TYPE telegram_mid AS STRUCT(\n\
             \x20   user_id   INT,   -- normalised to 0 for groups\n\
             \x20   topic_id  INT\n\
             );\n\
             CREATE TYPE message_id_v4 AS UNION(telegram telegram_mid, email INT);",
        );
        assert_eq!(decls.len(), 2);
        assert_eq!(decls[0].name, "telegram_mid");
        assert_eq!(decls[0].kind, TypeKind::Struct);
        assert_eq!(
            decls[0].members,
            vec![
                ("user_id".to_string(), "INT".to_string()),
                ("topic_id".to_string(), "INT".to_string()),
            ]
        );
        assert_eq!(
            decls[1].canonical(),
            "CREATE TYPE message_id_v4 AS UNION(telegram telegram_mid, email int)"
        );
    }

    /// A member name Turso requoted is a different member name, and the
    /// comparison has to say so. Both directions matter: a derive that has
    /// started quoting a keyword must match a database that stores it
    /// quoted, and must *not* match a migration that wrote it bare — the
    /// second is the signal that the migration text needs updating.
    #[test]
    fn a_quoted_member_name_is_not_the_bare_one() {
        let decls = parse_create_types(r#"CREATE TYPE k AS UNION("first" INT, second INT)"#);
        assert_eq!(
            decls[0].members,
            vec![
                (r#""first""#.to_string(), "INT".to_string()),
                ("second".to_string(), "INT".to_string()),
            ]
        );

        let stored = index_by_name(parse_create_types(
            r#"CREATE TYPE k AS UNION("first" INT, second INT)"#,
        ));
        let drift = check_declarations(
            r#"CREATE TYPE k AS UNION("first" INT, second INT)"#,
            &stored,
        );
        assert!(drift.is_empty(), "{drift}");

        let drift = check_declarations("CREATE TYPE k AS UNION(first INT, second INT)", &stored);
        assert_eq!(drift.differs.len(), 1);
    }

    #[test]
    fn skips_domains_and_other_create_statements() {
        let decls = parse_create_types(
            "CREATE TYPE bigint(value integer) BASE integer;\
             CREATE TYPE uuid(value text) BASE blob ENCODE uuid_blob(value);\
             CREATE TABLE t(a INT);\
             CREATE TYPE x AS STRUCT(a INT);",
        );
        assert_eq!(decls.len(), 1);
        assert_eq!(decls[0].name, "x");
    }

    #[test]
    fn formatting_and_case_do_not_count_as_drift() {
        let a = parse_create_types("create type Foo as struct(A int, B text)");
        let b = parse_create_types("CREATE TYPE foo AS STRUCT(\n  a   INT,\n  b   TEXT\n)");
        assert_eq!(a[0].canonical(), b[0].canonical());
    }

    /// The whole point: two same-typed members swapped is drift, even
    /// though the set of members is identical.
    #[test]
    fn member_order_counts_as_drift() {
        let derived = "CREATE TYPE p AS STRUCT(first_name TEXT, last_name TEXT)";
        let stored = index_by_name(parse_create_types(
            "CREATE TYPE p AS STRUCT(last_name TEXT, first_name TEXT)",
        ));
        let drift = check_declarations(derived, &stored);
        assert!(drift.missing.is_empty());
        assert_eq!(drift.differs.len(), 1);
        assert_eq!(drift.differs[0].0, "p");
    }

    /// Turso re-renders a declaration when an `ALTER TYPE` changes it, with
    /// a space before the member list and `DROPPED` at the position of a
    /// dropped field. Neither is drift against the derive's own spelling.
    #[test]
    fn a_declaration_that_alter_type_rewrote_compares_equal() {
        let stored = index_by_name(parse_create_types(
            "CREATE TYPE tg AS STRUCT (chat_id INT, handle TEXT, DROPPED, access_hash INT);\
             CREATE TYPE social AS UNION (telegram tg, slack TEXT)",
        ));
        assert_eq!(
            stored["tg"].members[2],
            ("DROPPED".to_string(), String::new())
        );
        assert_eq!(
            stored["tg"].canonical(),
            "CREATE TYPE tg AS STRUCT(chat_id int, handle text, dropped, access_hash int)"
        );
        let derived = "CREATE TYPE tg AS STRUCT(chat_id INT, handle TEXT, DROPPED, access_hash INT); \
                       CREATE TYPE social AS UNION(telegram tg, slack TEXT)";
        let drift = check_declarations(derived, &stored);
        assert!(drift.is_empty(), "{drift}");
    }

    /// A tombstone is a member: where it is, and that it is one, both count.
    #[test]
    fn a_dropped_field_counts_as_a_member() {
        let stored = index_by_name(parse_create_types(
            "CREATE TYPE tg AS STRUCT (chat_id INT, handle TEXT, DROPPED, access_hash INT)",
        ));
        for derived in [
            // the field is still there
            "CREATE TYPE tg AS STRUCT(chat_id INT, handle TEXT, photo_id TEXT, access_hash INT)",
            // the tombstone is left out, so `access_hash` is one position early
            "CREATE TYPE tg AS STRUCT(chat_id INT, handle TEXT, access_hash INT)",
            // the tombstone is at another position
            "CREATE TYPE tg AS STRUCT(chat_id INT, DROPPED, handle TEXT, access_hash INT)",
            "CREATE TYPE tg AS STRUCT(chat_id INT, handle TEXT, access_hash INT, DROPPED)",
            // a field with the name, which is not a tombstone
            "CREATE TYPE tg AS STRUCT(chat_id INT, handle TEXT, dropped INT, access_hash INT)",
            // the field that was added is missing, has another label, another name
            "CREATE TYPE tg AS STRUCT(chat_id INT, handle TEXT, DROPPED)",
            "CREATE TYPE tg AS STRUCT(chat_id INT, handle TEXT, DROPPED, access_hash TEXT)",
            "CREATE TYPE tg AS STRUCT(chat_id INT, username TEXT, DROPPED, access_hash INT)",
        ] {
            let drift = check_declarations(derived, &stored);
            assert_eq!(drift.differs.len(), 1, "{derived}");
        }
    }

    /// Migrations that change a type in place, replayed: the result is the
    /// declaration Turso holds after them, tombstone and all.
    #[test]
    fn alter_type_statements_are_replayed_in_order() {
        let types = declared_after([
            "CREATE TYPE tg AS STRUCT(chat_id INTEGER, username TEXT, photo_id TEXT);\n\
             CREATE TYPE social AS UNION(telegram tg, slack TEXT);",
            "-- ALTER TYPE tg DROP FIELD chat_id; (only a comment)\n\
             ALTER TYPE tg ADD FIELD access_hash INT;\n\
             alter type TG rename field USERNAME to handle;\n\
             ALTER TYPE tg DROP FIELD IF EXISTS photo_id;\n\
             ALTER TYPE tg DROP FIELD IF EXISTS photo_id;\n\
             ALTER TYPE tg ALTER FIELD chat_id TYPE INT;\n\
             ALTER TABLE contacts ADD COLUMN note TEXT;",
            "ALTER TYPE social ADD VARIANT IF NOT EXISTS slack TEXT;\n\
             ALTER TYPE social ADD VARIANT signal\n    INT",
            "ALTER TYPE tg ADD FIELD IF NOT EXISTS access_hash TEXT;\n\
             ALTER TYPE tg ADD FIELD photo_id TEXT",
        ]);
        assert_eq!(
            types["tg"].canonical(),
            "CREATE TYPE tg AS STRUCT(chat_id int, handle text, dropped, access_hash int, photo_id text)"
        );
        assert_eq!(
            types["social"].canonical(),
            "CREATE TYPE social AS UNION(telegram tg, slack text, signal int)"
        );

        // And that is what the derive of the mapping that followed them
        // emits, so the golden comparison is empty.
        let drift = check_declarations(
            "CREATE TYPE tg AS STRUCT(chat_id INT, handle TEXT, DROPPED, access_hash INT, photo_id TEXT); \
             CREATE TYPE social AS UNION(telegram tg, slack TEXT, signal INT)",
            &types,
        );
        assert!(drift.is_empty(), "{drift}");
    }

    /// What a replay must leave alone: statements of the wrong kind for the
    /// type, and names nothing declared.
    #[test]
    fn an_alter_type_that_cannot_apply_changes_nothing() {
        let before = declared_after([
            "CREATE TYPE p AS STRUCT(a INT, b TEXT); CREATE TYPE u AS UNION(x INT)",
        ]);
        let after = declared_after([
            "CREATE TYPE p AS STRUCT(a INT, b TEXT); CREATE TYPE u AS UNION(x INT)",
            "ALTER TYPE p ADD VARIANT c INT;\
             ALTER TYPE u ADD FIELD c INT;\
             ALTER TYPE u DROP FIELD x;\
             ALTER TYPE p DROP FIELD nope;\
             ALTER TYPE p RENAME FIELD nope TO c;\
             ALTER TYPE p ALTER FIELD nope TYPE INT;\
             ALTER TYPE missing ADD FIELD c INT;\
             ALTER TYPE p RENAME TO q;\
             ALTER TYPE color ADD VALUE 'blue'",
        ]);
        assert_eq!(before, after);
    }

    /// A name that was dropped can be added again, and is then a new field
    /// at the end: the tombstone is not found by the name it had.
    #[test]
    fn a_dropped_name_is_free_again() {
        let types = declared_after([
            "CREATE TYPE p AS STRUCT(a INT, b TEXT)",
            "ALTER TYPE p DROP FIELD a; ALTER TYPE p DROP FIELD IF EXISTS a; \
             ALTER TYPE p ADD FIELD IF NOT EXISTS a TEXT; ALTER TYPE p RENAME FIELD \"b\" TO c",
        ]);
        assert_eq!(
            types["p"].canonical(),
            "CREATE TYPE p AS STRUCT(dropped, c text, a text)"
        );
    }

    /// A type rebuilt under its own name starts over.
    #[test]
    fn a_later_create_type_replaces_the_earlier_one() {
        let types = declared_after([
            "CREATE TYPE p AS STRUCT(a INT); ALTER TYPE p ADD FIELD b INT",
            "CREATE TYPE p AS STRUCT(z TEXT)",
        ]);
        assert_eq!(types["p"].canonical(), "CREATE TYPE p AS STRUCT(z text)");
    }

    #[test]
    fn reports_a_type_the_database_never_declared() {
        let stored = index_by_name(parse_create_types("CREATE TYPE other AS STRUCT(a INT)"));
        let drift = check_declarations("CREATE TYPE p AS STRUCT(a INT)", &stored);
        assert_eq!(drift.missing, vec!["p".to_string()]);
    }

    /// Extra declarations on the stored side are not drift — superseded
    /// union versions live in the same database forever.
    #[test]
    fn extra_stored_types_are_ignored() {
        let stored = index_by_name(parse_create_types(
            "CREATE TYPE p AS STRUCT(a INT); CREATE TYPE p_v0 AS STRUCT(b TEXT)",
        ));
        let drift = check_declarations("CREATE TYPE p AS STRUCT(a INT)", &stored);
        assert!(drift.is_empty(), "{drift}");
    }
}
