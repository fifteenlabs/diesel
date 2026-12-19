//! `#[derive(UnionSchema)]` — emit the trait + per-type ToSql/FromSql glue
//! for turbo-diesel's UNION support.
//!
//! Variant shape → wire shape:
//!
//! * `Variant(T)` (single tuple field) → **scalar** UNION variant. Outer
//!   record column is the scalar value itself.
//! * `Variant { a: Ta, b: Tb, … }` (named fields) → **struct** UNION
//!   variant. Outer record column is a BLOB containing the inner struct's
//!   own SQLite record.
//! * `#[union(boxed)] Variant(Box<T>)` → **boxed struct** variant. Same
//!   wire format as a struct variant, but the enum holds one pointer
//!   (`Box<T>`) instead of inlining all the fields — keeps big variants
//!   from blowing up the enum's stack size. `T` must derive
//!   [`UnionStructPayload`].
//! * `Variant(T1, T2, …)` (tuple with >1 field) → error; use named fields
//!   for multi-field variants (keeps the Rust↔SQL mapping unambiguous).
//! * `Variant` (unit) → error; pick a scalar placeholder if you need a
//!   "none of the above" case.
//!
//! # Names in the DDL are not derived from Rust idents by default
//!
//! They are derived *by* default and that default is frequently wrong, so
//! the attributes exist and the golden tests exist to make a wrong one
//! visible. `snake_case(VariantIdent)` turns `WhatsAppContact` into
//! `whats_app_contact` where every migration in this repo says
//! `whatsapp_contact`, and the struct type for a variant defaults to
//! `<tag>_t` where the migrations use semantic names (`telegram_mid`,
//! `signal_contact_data_v2`) and share one type across several variants
//! (`whatsapp_dialog_id` covers contact, group and newsletter). None of
//! that is a defect in the migrations: a struct type is a schema object
//! with a life of its own, and `<tag>_t` cannot express a shared one.
//!
//! So:
//!
//! * `#[union(name = "…")]` on the enum — the UNION type's name.
//!   Defaults to `snake_case(EnumIdent)`.
//! * `#[union(tag = "…")]` on a variant — its tag name in the DDL and in
//!   `union_extract(col, '…')`. Defaults to `snake_case(VariantIdent)`.
//!   The *wire* tag is the declaration index either way; this is the name.
//!   Whatever it is, the generated code spells it the way Turso will store
//!   it rather than the way it was written here — see [`stored_name`], the
//!   short version being that a tag Turso has to quote is *named* with the
//!   quotes from then on.
//! * `#[union(struct_type = "…")]` on a struct or boxed variant — the name
//!   of its `CREATE TYPE … AS STRUCT(…)`. Defaults to `<tag>_t`. Two
//!   variants may name the same type, in which case one statement is
//!   emitted (they must then have identical field lists, which the golden
//!   test checks).
//! * `#[union(sql_type = …)]` on a field — the SQL type it is stored as,
//!   overriding [`TursoFieldType`]'s default for its Rust type. The escape
//!   hatch for a Rust type whose storage is a per-field decision rather
//!   than a property of the type, e.g. a `Vec<SharedString>` stored as a
//!   JSON array in TEXT.
//! * `#[union(dropped)]` on a field of a struct variant or of a payload —
//!   the position of a field that `ALTER TYPE … DROP FIELD` dropped. See
//!   the next section.
//!
//! # A struct type that changes
//!
//! Turso changes a STRUCT type in place: `ALTER TYPE t ADD FIELD f type`,
//! `DROP FIELD f`, `RENAME FIELD a TO b` and `ALTER FIELD f TYPE type`
//! rewrite the declaration and no row. A stored value is a record read by
//! position, so the Rust side has to keep the positions:
//!
//! * **A new field goes last and is an `Option`.** `ADD FIELD` appends, and
//!   a row written before it has no value there. The decoder reads a record
//!   with fewer values than the type has fields the way the engine does —
//!   the missing trailing fields are NULL — so `Option<T>` is `None` and any
//!   other type is the field's own "unexpected NULL" error. A record with
//!   *more* values than the type declares is still a `FieldCount` error:
//!   that is an old build reading a newer database, and it must not guess.
//! * **A dropped field keeps its position.** `DROP FIELD` leaves a
//!   tombstone, written `DROPPED` in the declaration, and the fields after
//!   it do not move. Keep the Rust field, give it the type `()` and mark it
//!   `#[union(dropped)]`: it encodes as NULL, whatever an old row holds
//!   there is skipped, `create_type_sql` writes `DROPPED`, and no field
//!   identifier is emitted for it. Its name in the field-name lists is the
//!   empty string.
//! * **A renamed field is a renamed Rust field**, and a field's declared
//!   type is a label the derive spells from the Rust type — `INT` for an
//!   `i64`, so `ADD FIELD f INT`, not `BIGINT`, or the declarations differ.
//!
//! # The identifier module
//!
//! Beside the impls, the derive emits a module named `snake_case(EnumIdent)`
//! holding one type per variant and one per struct field — the same trick
//! `table!` plays with columns, and for the same reason: it is what makes
//! a field access an expression the compiler checks rather than a string in
//! a `dsl::sql` fragment.
//!
//! ```ignore
//! // for `enum MessageId { #[union(struct_type = "telegram_mid")] Telegram { chat_id: TgChatId, … } }`
//! message_id::telegram::variant     // union_extract(<col>, 'telegram')
//! message_id::telegram::fields      // the STRUCT's field set, as a type
//! message_id::telegram::chat_id     // struct_extract(…, 'chat_id')
//! message_id::telegram::TAG_NAME    // "telegram"
//! ```
//!
//! Used through `diesel::turso::union::{UnionExpressionMethods,
//! CompositeExpressionMethods}` — see `diesel::turso::union::expr`.
//!
//! Three things follow from the module being named after the enum:
//!
//! * A union enum cannot share a scope with a `table!` of the same
//!   snake_case name — two items would want to be `keyed`. Rename one; the
//!   DDL name is `#[union(name = "…")]` and is unaffected.
//! * A variant's tag has to be a Rust identifier, since it names the
//!   submodule.
//! * A struct field cannot be called `variant`, `fields` or `TAG_NAME`,
//!   which are the names the submodule already uses. Each is a compile
//!   error that says so.
//!
//! Field types are named as the enum names them (`TgChatId`), which the
//! module can only resolve because it opens with `use super::*`, and their
//! SQL types are hidden aliases at the module's own level so the variant
//! submodules never reach two scopes up.
//!
//! # `#[derive(UnionStructPayload)]`
//!
//! Implement the `UnionStructPayload` trait on a plain struct with named
//! fields. Pairs with `#[union(boxed)]` to give a UNION enum variant a
//! boxed payload whose fields are laid out via the struct's declaration
//! order.
//!
//! It emits an identifier module too, one level shallower — the payload's
//! fields are `signal_contact_payload::aci`, not
//! `social_data::signal_contact::aci`, because the enum's derive can see
//! the payload only as a name and cannot enumerate its fields. The payload
//! type itself is the composite marker the fields are typed against, so
//! `col.extract(signal_contact::variant).field(signal_contact_payload::aci)`
//! type-checks exactly as an inline struct variant's does.

use heck::ToSnakeCase;
use proc_macro2::TokenStream as TokenStream2;
use quote::{ToTokens, format_ident, quote};
use syn::{Attribute, Data, DataStruct, DeriveInput, Fields, Ident, LitStr, Type, Variant};

/// A UNION variant tag or STRUCT field name as **Turso stores it**, which is
/// not always as it was written.
///
/// # The name is not kept verbatim
///
/// `CREATE TYPE k AS UNION(first INT, second INT)` is accepted, and then
/// Turso re-renders the statement from its own AST before persisting it
/// (`Insn::ParseSchema` re-reads the canonical text, so the registry is
/// populated from the re-render, not from what was typed). The re-render
/// quotes any member name that would not lex back as a plain identifier —
/// and `first` is a keyword, so what lands in `sqlite_turso_types` is
/// `AS UNION("first" INT, second INT)`. The quotes then *are part of the
/// variant's name*: `union_tag(col)` hands back the seven-character string
/// `"first"`, and `union_extract(col, 'first')` is not a NULL but a hard
/// `Parse error: cannot resolve union variant 'first'`.
///
/// Nothing about the whole-value path notices, because `ToSql` binds the
/// wire blob and never names the tag. So a union with a keyword variant
/// inserts, selects and round-trips perfectly, and fails the first time
/// anyone asks which variant a row holds. That is the failure this function
/// exists to prevent, and it is reachable by default: the derive snake_cases
/// the variant ident, so `First`, `Last`, `Next`, `Key`, `Order` and every
/// other keyword land on it without anyone writing a string.
///
/// # The rule
///
/// Verbatim from `turso::core::util::quote_identifier`, which is what the
/// re-render calls: quote when the name is empty, starts with an ASCII
/// digit, contains anything outside `[A-Za-z0-9_]`, or is a quotable
/// keyword — escaping an embedded `"` by doubling it. Case is *not*
/// touched (unlike the type's own name, which Turso lowercases), and
/// resolution is case-insensitive, so `Telegram` stays `Telegram`.
///
/// Two consequences worth stating, because both look like the opposite:
///
/// * A name written quoted in the DDL that does **not** need quoting comes
///   back bare — `UNION("telegram" INT)` stores `telegram`. The stored
///   spelling is a function of the name, never of how it was written.
/// * `INT`, `TEXT`, `BLOB`, `REAL` and friends lex as `TK_TYPE`, not as
///   keywords, so a variant called `text` is stored bare. The keyword list
///   is the lexer's, which is why this asks the lexer.
///
/// Applied at expansion time rather than in `walk_ast`, so `TAG_NAME` is a
/// string literal that `Extract` can push as-is and a caller can compare
/// `union_tag(col)` against — one spelling, no allocation per query, and no
/// second place for the rule to live.
///
/// # The escaping is one-sided, on purpose
///
/// The `"` doubling above is Turso's identifier rule. It is *not* the rule
/// for the context this string is finally pushed into: `Extract::walk_ast`
/// puts it between single quotes, as `union_extract(col, '…')`, and a `'`
/// inside would end that literal. Doubling `'` here instead would corrupt
/// the DDL, where the same string is an identifier — `"it''s"` and `"it's"`
/// are two different names. So the apostrophe is refused at the source
/// instead; see [`reject_apostrophe`].
/// Refuse a name carrying an apostrophe, because [`stored_name`]'s escaping
/// is one-sided relative to where the result is used.
///
/// `stored_name` doubles an embedded `"`, which is right for the DDL —
/// `CREATE TYPE … AS UNION("we""ird" INT)` — and right for the *name*, since
/// that is the spelling Turso stores. But the same string is then pushed
/// between **single** quotes by `Extract::walk_ast` and `GetField::walk_ast`
/// in `turso::union::expr`, as `union_extract(col, '…')`, and nothing doubles
/// a `'` on the way. `#[union(tag = "it's")]` would render
/// `union_extract(col, '"it's"')`, which does not parse.
///
/// It could be escaped at the push site instead, but that would mean an
/// allocation per query to carry a spelling nothing wants: `TAG_NAME` is a
/// const precisely so the rendering can push it as-is. And there is nothing
/// to lose by refusing it — a UNION variant is named by a Rust enum variant.
///
/// A tag also has to parse as an `Ident` further down, in
/// `emit_identifier_module`, which happens to exclude `'` as well. That check
/// is about naming a Rust module, not about SQL, and it would stop covering
/// this the moment the generated module took its name from the variant's own
/// ident instead of its tag. So the SQL-shaped rule is stated where it
/// belongs, with the diagnostic that names the real reason.
fn reject_apostrophe(name: &str, spanned: &Variant) -> syn::Result<()> {
    if name.contains('\'') {
        return Err(syn::Error::new_spanned(
            spanned,
            format!(
                "UnionSchema: tag {name:?} contains an apostrophe. The tag is pushed into \
                 a SQL string literal — `union_extract(col, '<tag>')` — so a `'` would end \
                 that literal and the query would not parse. Spell a `#[union(tag = \"…\")]` \
                 without one"
            ),
        ));
    }
    Ok(())
}

fn stored_name(name: &str) -> String {
    let needs_quoting = name.is_empty()
        || name.as_bytes()[0].is_ascii_digit()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || turso_ast::keyword::is_quotable_keyword(name.as_bytes());
    if needs_quoting {
        format!("\"{}\"", name.replace('"', "\"\""))
    } else {
        name.to_string()
    }
}

pub(crate) fn expand_union_schema(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let enum_ident = &input.ident;

    let data = match &input.data {
        Data::Enum(e) => e,
        _ => {
            return Err(syn::Error::new_spanned(
                &input.ident,
                "UnionSchema can only be derived on enums",
            ));
        }
    };

    let attrs = UnionAttrs::parse(&input.attrs)?;
    attrs.reject(&input.attrs, &["name"], "the enum")?;
    let type_name = attrs
        .name
        .clone()
        .unwrap_or_else(|| enum_ident.to_string().to_snake_case());

    let variants: Vec<ParsedVariant> = data
        .variants
        .iter()
        .map(ParsedVariant::from_syn)
        .collect::<syn::Result<_>>()?;
    if variants.len() > u8::MAX as usize + 1 {
        return Err(syn::Error::new_spanned(
            enum_ident,
            "UnionSchema: at most 256 variants supported (tag index is a u8)",
        ));
    }

    // Every name below is the *stored* spelling — see [`stored_name`]. The
    // Rust-side spelling survives only where it names a Rust item (the
    // variant's module), because that is the one place Turso never sees.
    let variant_names: Vec<String> = variants.iter().map(|v| stored_name(&v.tag)).collect();
    let variant_field_lits: Vec<TokenStream2> = variants
        .iter()
        .map(|v| match &v.shape {
            VariantShape::Struct { fields } => {
                let names: Vec<String> = fields.iter().map(|f| f.listed_name()).collect();
                quote! { &[ #(#names),* ] }
            }
            VariantShape::Scalar { .. } => quote! { &[] },
            VariantShape::BoxedStruct { payload_ty } => quote! {
                <#payload_ty as ::diesel::turso::union::UnionStructPayload>::FIELD_NAMES
            },
        })
        .collect();
    let tag_index_arms = variants
        .iter()
        .enumerate()
        .map(|(i, v)| v.emit_tag_index_arm(i as u8));
    let encode_arms = variants.iter().map(|v| v.emit_encode_arm());
    let decode_arms = variants
        .iter()
        .enumerate()
        .map(|(i, v)| v.emit_decode_arm(enum_ident, i as u8));
    let create_type_sql = emit_create_type_sql(&type_name, &variants);
    let identifiers = emit_identifier_module(&input.vis, enum_ident, &variants)?;

    let tokens = quote! {
        #identifiers

        impl ::diesel::turso::union::UnionSchema for #enum_ident {
            fn type_name() -> &'static str { #type_name }
            fn variants() -> &'static [&'static str] { &[ #(#variant_names),* ] }
            fn variant_fields() -> &'static [&'static [&'static str]] {
                &[ #(#variant_field_lits),* ]
            }
            fn tag_index(&self) -> u8 {
                match self { #(#tag_index_arms)* }
            }
            fn encode_outer(
                &self,
            ) -> ::diesel::turso::union::EncodeResult<::diesel::turso::driver::Value> {
                match self { #(#encode_arms),* }
            }
            fn decode(
                __index: u8,
                __outer: ::diesel::turso::driver::Value,
            ) -> ::std::result::Result<Self, ::diesel::turso::union::DecodeError> {
                match __index {
                    #(#decode_arms)*
                    other => ::std::result::Result::Err(
                        ::diesel::turso::union::DecodeError::UnknownVariant {
                            index: other,
                            expected: <Self as ::diesel::turso::union::UnionSchema>::variants(),
                        },
                    ),
                }
            }
            fn create_type_sql() -> ::std::string::String { #create_type_sql }
        }

        impl ::diesel::serialize::ToSql<
            ::diesel::turso::union::TaggedUnion<#enum_ident>,
            ::diesel::turso::Turso,
        > for #enum_ident {
            fn to_sql(
                &self,
                __out: &mut ::diesel::serialize::Output<'_, '_, ::diesel::turso::Turso>,
            ) -> ::diesel::serialize::Result {
                ::diesel::turso::union::encode_for_bind(self, __out)
            }
        }

        impl ::diesel::deserialize::FromSql<
            ::diesel::turso::union::TaggedUnion<#enum_ident>,
            ::diesel::turso::Turso,
        > for #enum_ident {
            fn from_sql(
                __bytes: ::diesel::turso::TursoValue<'_>,
            ) -> ::diesel::deserialize::Result<Self> {
                ::diesel::turso::union::decode_from_blob::<Self>(__bytes)
            }
        }
    };

    Ok(tokens)
}

// ----- identifier modules --------------------------------------------------

/// The identifier module: one type per variant and per struct field, in a
/// `snake_case(EnumIdent)` module beside the enum, the way `table!` emits
/// one type per column.
///
/// It is what turns `struct_extract(union_extract(mid, 'telegram'),
/// 'chat_id')` from a string into `mid.extract(telegram::variant)
/// .field(telegram::chat_id)` — see `diesel::turso::union::expr`.
///
/// The module opens with `use super::*` so a field's Rust type can be named
/// the way the enum names it (`TgChatId`, a `use` alias in the enum's
/// module, resolves from a child module). Each field's SQL type is then a
/// hidden alias at the module's own level, so the per-variant submodules
/// never have to reach two scopes up for anything but their own generated
/// items.
fn emit_identifier_module(
    vis: &syn::Visibility,
    enum_ident: &Ident,
    variants: &[ParsedVariant],
) -> syn::Result<TokenStream2> {
    let mod_ident = format_ident!("{}", enum_ident.to_string().to_snake_case());
    let mod_doc = format!(
        "Identifier types for the `{enum_ident}` UNION, generated by \
         `#[derive(UnionSchema)]`.\n\n\
         One module per variant, holding a `variant` selector and — for a \
         struct variant — a `fields` marker and one type per field. Used \
         with `diesel::turso::union::{{UnionExpressionMethods, \
         CompositeExpressionMethods}}`:\n\n\
         ```ignore\n\
         col.extract({first}::variant).is_not_null()\n\
         col.extract({first}::variant).field({first}::some_field).eq(x)\n\
         ```",
        first = variants
            .first()
            .map(|v| v.tag.clone())
            .unwrap_or_else(|| "variant".into()),
    );

    let mut aliases: Vec<TokenStream2> = Vec::new();
    let mut variant_mods: Vec<TokenStream2> = Vec::new();

    for (index, variant) in variants.iter().enumerate() {
        let tag = &variant.tag;
        // The tag as SQL sees it, which is the tag as written unless Turso
        // will requote it — see [`stored_name`]. Everything the generated
        // code hands to the database uses this; only the module ident below
        // uses the Rust spelling, because it names a Rust item.
        let sql_tag = stored_name(tag);
        let tag_ident = syn::parse_str::<Ident>(tag).map_err(|_| {
            syn::Error::new_spanned(
                &variant.ident,
                format!(
                    "UnionSchema: tag {tag:?} is not a Rust identifier, so it cannot name \
                     the variant's module — spell a `#[union(tag = \"…\")]` that is"
                ),
            )
        })?;
        let tag_index = index as u8;

        let (payload, body) = match &variant.shape {
            VariantShape::Scalar { field } => {
                let alias = format_ident!("__sql_{}", tag_ident);
                let st = field.sql_type_tokens();
                aliases.push(quote! {
                    #[doc(hidden)]
                    pub type #alias = ::diesel::turso::union::NullableOf<#st>;
                });
                // A scalar variant has no fields, and `.field(…)` on one is
                // a compile error for the good reason that `struct_extract`
                // of a scalar is not a thing Turso can do.
                (quote! { super::#alias }, quote! {})
            }
            VariantShape::Struct { fields } => {
                let mut field_types = Vec::new();
                for (position, field) in fields.iter().enumerate() {
                    // A dropped field has no identifier: there is nothing to
                    // extract. The fields after it keep their positions.
                    if field.dropped {
                        continue;
                    }
                    let field_ident = &field.ident;
                    let name = field_ident.to_string();
                    if matches!(name.as_str(), "variant" | "fields" | "TAG_NAME") {
                        return Err(syn::Error::new_spanned(
                            field_ident,
                            format!(
                                "UnionSchema: a field named `{name}` would collide with the \
                                 generated `{name}` in `{mod_ident}::{tag}` — rename it"
                            ),
                        ));
                    }
                    let sql_name = field.stored_name();
                    let alias = format_ident!("__sql_{}_{}", tag_ident, field_ident);
                    let st = field.sql_type_tokens();
                    aliases.push(quote! {
                        #[doc(hidden)]
                        pub type #alias = ::diesel::turso::union::NullableOf<#st>;
                    });
                    let doc = format!(
                        "`struct_extract(union_extract(<col>, '{sql_tag}'), '{sql_name}')`, \
                         as an expression."
                    );
                    field_types.push(quote! {
                        #[doc = #doc]
                        #[derive(Debug, Clone, Copy, Default, ::diesel::query_builder::QueryId)]
                        pub struct #field_ident;

                        impl ::diesel::turso::union::CompositeField for #field_ident {
                            type Shape = fields;
                            type SqlType = super::#alias;
                            const NAME: &'static str = #sql_name;
                            const INDEX: usize = #position;
                        }
                    });
                }
                let names: Vec<String> = fields.iter().map(|f| f.listed_name()).collect();
                let fields_doc = format!(
                    "The field set of `{}`, the STRUCT behind the `{tag}` variant. \
                     Fields are typed against it, so a field of some other variant \
                     cannot be projected out of this one.",
                    variant.struct_type,
                );
                (
                    quote! { ::diesel::turso::union::NullableComposite<fields> },
                    quote! {
                        #[doc = #fields_doc]
                        #[derive(Debug, Clone, Copy, Default, ::diesel::query_builder::QueryId)]
                        pub struct fields;

                        impl ::diesel::turso::union::CompositeShape for fields {
                            const FIELD_NAMES: &'static [&'static str] = &[ #(#names),* ];
                        }

                        #(#field_types)*
                    },
                )
            }
            VariantShape::BoxedStruct { payload_ty } => {
                let alias = format_ident!("__payload_{}", tag_ident);
                aliases.push(quote! {
                    #[doc(hidden)]
                    pub type #alias = #payload_ty;
                });
                // A boxed variant's fields belong to the payload type, which
                // this derive can see only as a name — so the payload's own
                // `#[derive(UnionStructPayload)]` emits them, and the shape
                // marker here *is* the payload type. `.field(…)` works the
                // same; the field path is spelled from the payload's module.
                (
                    quote! { ::diesel::turso::union::NullableComposite<super::#alias> },
                    quote! {},
                )
            }
        };

        let variant_doc = format!(
            "`union_extract(<col>, '{sql_tag}')` — the `{}` variant's payload, \
             NULL for a row holding any other variant.",
            variant.ident,
        );
        variant_mods.push(quote! {
            #[doc = #variant_doc]
            pub mod #tag_ident {
                /// This variant's tag as the database holds it: the string
                /// `union_tag(col)` returns, the literal `union_extract`
                /// resolves against, and the member name in the DDL — one
                /// spelling for all three, which for a tag Turso requotes
                /// (a keyword, say) carries the quotes.
                ///
                /// The same value as `UnionVariant::TAG_NAME`, repeated
                /// here as a plain const so a `union_tag(col).eq(…)`
                /// comparison needs no trait import.
                pub const TAG_NAME: &str = #sql_tag;

                #[doc = #variant_doc]
                #[derive(Debug, Clone, Copy, Default, ::diesel::query_builder::QueryId)]
                pub struct variant;

                impl ::diesel::turso::union::UnionVariant for variant {
                    type Union = super::__Union;
                    type Payload = #payload;
                    const TAG: u8 = #tag_index;
                    const TAG_NAME: &'static str = #sql_tag;
                }

                #body
            }
        });
    }

    Ok(quote! {
        #[doc = #mod_doc]
        #[allow(non_camel_case_types, non_snake_case, unused_imports)]
        #vis mod #mod_ident {
            use super::*;

            /// What a `table!` column of this union is declared as.
            pub type SqlType = ::diesel::turso::union::TaggedUnion<super::#enum_ident>;

            #[doc(hidden)]
            pub type __Union = super::#enum_ident;

            #(#aliases)*

            #(#variant_mods)*
        }
    })
}

/// The identifier module for a `#[derive(UnionStructPayload)]` payload —
/// one type per field, addressing the payload wherever it is used as a
/// boxed variant's shape.
///
/// Same layout as a struct variant's submodule, one level shallower:
/// `signal_contact_payload::aci` rather than
/// `social_data::signal_contact::aci`. The payload type itself is the
/// composite marker, because it is the only name both derives share.
fn emit_payload_identifier_module(
    vis: &syn::Visibility,
    struct_ident: &Ident,
    fields: &[ParsedField],
) -> TokenStream2 {
    let mod_ident = format_ident!("{}", struct_ident.to_string().to_snake_case());
    let mod_doc = format!(
        "Identifier types for the fields of [`{struct_ident}`](super::{struct_ident}), \
         generated by `#[derive(UnionStructPayload)]`.\n\n\
         Reached through the boxed UNION variant that carries the payload:\n\n\
         ```ignore\n\
         col.extract(some_variant::variant).field({mod_ident}::some_field)\n\
         ```"
    );

    let mut aliases = Vec::new();
    let mut field_types = Vec::new();
    for (position, field) in fields.iter().enumerate() {
        if field.dropped {
            continue;
        }
        let field_ident = &field.ident;
        let name = field.stored_name();
        let alias = format_ident!("__sql_{}", field_ident);
        let st = field.sql_type_tokens();
        aliases.push(quote! {
            #[doc(hidden)]
            pub type #alias = ::diesel::turso::union::NullableOf<#st>;
        });
        let doc = format!("`struct_extract(<payload>, '{name}')`, as an expression.");
        field_types.push(quote! {
            #[doc = #doc]
            #[derive(Debug, Clone, Copy, Default, ::diesel::query_builder::QueryId)]
            pub struct #field_ident;

            impl ::diesel::turso::union::CompositeField for #field_ident {
                type Shape = super::#struct_ident;
                type SqlType = #alias;
                const NAME: &'static str = #name;
                const INDEX: usize = #position;
            }
        });
    }

    quote! {
        #[doc = #mod_doc]
        #[allow(non_camel_case_types, non_snake_case, unused_imports)]
        #vis mod #mod_ident {
            use super::*;

            #(#aliases)*
            #(#field_types)*
        }
    }
}

// ----- parsing -------------------------------------------------------------

enum VariantShape {
    /// `Variant(T)` — scalar; outer column is the scalar itself. Boxed
    /// because a `ParsedField` holds two `syn::Type`s and the other two
    /// shapes are a `Vec` and a single type.
    Scalar { field: Box<ParsedField> },
    /// `Variant { f1: T1, f2: T2, … }` — struct; outer column is a BLOB.
    Struct { fields: Vec<ParsedField> },
    /// `#[union(boxed)] Variant(Box<T>)` — struct wire format, but the
    /// enum holds `Box<T>` so the variant is one pointer wide. `T` must
    /// implement `UnionStructPayload`.
    BoxedStruct { payload_ty: Box<syn::Type> },
}

struct ParsedField {
    ident: Ident,
    ty: syn::Type,
    /// `#[union(sql_type = …)]`, when the type's `TursoFieldType` default
    /// is not what this field wants.
    sql_type: Option<syn::Type>,
    /// The position of a dropped field: encoded as NULL, skipped on
    /// decode, declared as `DROPPED`. The Rust field is a `()`.
    dropped: bool,
}

impl ParsedField {
    /// This field's name as Turso stores it in the STRUCT declaration, and
    /// therefore as `struct_extract(…, '<name>')` has to spell it. Same rule
    /// and same hazard as a variant tag — see [`stored_name`].
    fn stored_name(&self) -> String {
        stored_name(&self.ident.to_string())
    }

    /// The entry of this field in `FIELD_NAMES` and `variant_fields()`: its
    /// stored name, or the empty string for the position of a dropped field
    /// — which no field can be named, since [`stored_name`] quotes it.
    fn listed_name(&self) -> String {
        if self.dropped {
            String::new()
        } else {
            self.stored_name()
        }
    }

    /// This field's entry in `AS STRUCT(…)`, as an expression of a `String`.
    fn ddl_entry(&self) -> TokenStream2 {
        if self.dropped {
            return quote! { ::std::string::String::from("DROPPED") };
        }
        let st = self.sql_type_tokens();
        let name = self.stored_name();
        quote! {
            ::std::format!(
                "{} {}",
                #name,
                ::diesel::turso::union::ddl_type_name::<#st>(),
            )
        }
    }

    /// The SQL type this field encodes through — the override if there is
    /// one, otherwise the Rust type's declared default.
    fn sql_type_tokens(&self) -> TokenStream2 {
        match &self.sql_type {
            Some(st) => quote! { #st },
            None => {
                let ty = &self.ty;
                quote! { <#ty as ::diesel::turso::union::TursoFieldType>::SqlType }
            }
        }
    }
}

struct ParsedVariant {
    ident: Ident,
    tag: String,
    /// Name of this variant's `CREATE TYPE … AS STRUCT(…)`. Meaningless
    /// (and unset) for scalar variants.
    struct_type: String,
    shape: VariantShape,
}

impl ParsedVariant {
    fn from_syn(v: &Variant) -> syn::Result<Self> {
        let ident = v.ident.clone();
        let attrs = UnionAttrs::parse(&v.attrs)?;
        attrs.reject(&v.attrs, &["tag", "struct_type", "boxed"], "a variant")?;
        let tag = attrs
            .tag
            .clone()
            .unwrap_or_else(|| ident.to_string().to_snake_case());
        reject_apostrophe(&tag, v)?;
        let struct_type = attrs
            .struct_type
            .clone()
            .unwrap_or_else(|| format!("{tag}_t"));
        let shape = match &v.fields {
            Fields::Unit => {
                return Err(syn::Error::new_spanned(
                    v,
                    "UnionSchema: unit variants aren't supported — use \
                     Variant(SomeType) for scalar variants or \
                     Variant { field: Ty } for struct variants",
                ));
            }
            Fields::Unnamed(u) if u.unnamed.len() == 1 => {
                let only = u.unnamed.first().expect("len == 1 checked above");
                let ty = only.ty.clone();
                if attrs.boxed {
                    let payload_ty = extract_box_inner(&ty).ok_or_else(|| {
                        syn::Error::new_spanned(
                            &ty,
                            "UnionSchema: #[union(boxed)] requires a Box<T> payload",
                        )
                    })?;
                    VariantShape::BoxedStruct {
                        payload_ty: Box::new(payload_ty),
                    }
                } else {
                    if attrs.struct_type.is_some() {
                        return Err(syn::Error::new_spanned(
                            v,
                            "UnionSchema: #[union(struct_type = …)] names a STRUCT type, \
                             but this is a scalar variant — its UNION entry is a storage \
                             class, not a named type",
                        ));
                    }
                    let field_attrs = UnionAttrs::parse(&only.attrs)?;
                    field_attrs.reject(
                        &only.attrs,
                        &["sql_type"],
                        "the value of a scalar variant",
                    )?;
                    VariantShape::Scalar {
                        field: Box::new(ParsedField {
                            ident: format_ident!("__v"),
                            ty,
                            sql_type: field_attrs.sql_type,
                            dropped: false,
                        }),
                    }
                }
            }
            Fields::Unnamed(_) => {
                return Err(syn::Error::new_spanned(
                    v,
                    "UnionSchema: multi-field tuple variants aren't supported — \
                     use named fields (Variant { a: Ta, b: Tb }) to disambiguate",
                ));
            }
            Fields::Named(named) => {
                if attrs.boxed {
                    return Err(syn::Error::new_spanned(
                        v,
                        "UnionSchema: #[union(boxed)] only applies to scalar-shape \
                         variants with a Box<T> payload; struct variants are already \
                         flat on the Rust side",
                    ));
                }
                let fields: Vec<ParsedField> = named
                    .named
                    .iter()
                    .map(ParsedField::from_syn)
                    .collect::<syn::Result<_>>()?;
                reject_only_dropped(&fields, v)?;
                VariantShape::Struct { fields }
            }
        };
        Ok(Self {
            ident,
            tag,
            struct_type,
            shape,
        })
    }

    fn emit_tag_index_arm(&self, idx: u8) -> TokenStream2 {
        let ident = &self.ident;
        match self.shape {
            VariantShape::Scalar { .. } | VariantShape::BoxedStruct { .. } => {
                quote! { Self::#ident(..) => #idx, }
            }
            VariantShape::Struct { .. } => quote! { Self::#ident { .. } => #idx, },
        }
    }

    fn emit_encode_arm(&self) -> TokenStream2 {
        let ident = &self.ident;
        match &self.shape {
            VariantShape::Scalar { field } => {
                let st = field.sql_type_tokens();
                quote! {
                    Self::#ident(__v) => ::diesel::turso::union::encode_field::<#st, _>(__v)
                }
            }
            VariantShape::Struct { fields } => {
                let binds = fields.iter().map(|f| {
                    let fi = &f.ident;
                    if f.dropped {
                        quote! { #fi: _ }
                    } else {
                        quote! { #fi }
                    }
                });
                let field_count = fields.len();
                let pushes = fields.iter().map(|f| {
                    let fi = &f.ident;
                    if f.dropped {
                        // What the engine's own writers put at the position
                        // of a dropped field.
                        return quote! {
                            __inner.push(::diesel::turso::driver::Value::Null);
                        };
                    }
                    let st = f.sql_type_tokens();
                    quote! {
                        __inner.push(::diesel::turso::union::encode_field::<#st, _>(#fi)?);
                    }
                });
                quote! {
                    Self::#ident { #(#binds),* } => {
                        let mut __inner: ::std::vec::Vec<::diesel::turso::driver::Value> =
                            ::std::vec::Vec::with_capacity(#field_count);
                        #(#pushes)*
                        ::std::result::Result::Ok(::diesel::turso::driver::Value::Blob(
                            ::diesel::turso::union::encode_record(&__inner),
                        ))
                    }
                }
            }
            VariantShape::BoxedStruct { payload_ty } => quote! {
                Self::#ident(__payload) => {
                    let __inner = <#payload_ty as ::diesel::turso::union::UnionStructPayload>
                        ::encode_fields(&**__payload)?;
                    ::std::result::Result::Ok(::diesel::turso::driver::Value::Blob(
                        ::diesel::turso::union::encode_record(&__inner),
                    ))
                }
            },
        }
    }

    fn emit_decode_arm(&self, enum_ident: &Ident, idx: u8) -> TokenStream2 {
        let tag = &self.tag;
        let ident = &self.ident;
        match &self.shape {
            VariantShape::Scalar { field } => {
                let ty = &field.ty;
                let st = field.sql_type_tokens();
                quote! {
                    #idx => {
                        let __value = ::diesel::turso::union::decode_field::<#st, #ty>(&__outer)
                            .map_err(|e| ::diesel::turso::union::DecodeError::Field {
                                variant: #tag,
                                field: "0",
                                message: ::std::string::ToString::to_string(&e),
                            })?;
                        ::std::result::Result::Ok(#enum_ident::#ident(__value))
                    }
                }
            }
            VariantShape::Struct { fields } => {
                let field_count = fields.len();
                let per_field = fields
                    .iter()
                    .map(|f| {
                        let fi = &f.ident;
                        let ty = &f.ty;
                        let name = fi.to_string();
                        let var = format_ident!("__field_{}", fi);
                        if f.dropped {
                            // Whatever an old row still holds there is not
                            // ours to read.
                            return quote! {
                                let _ = __it.next();
                            };
                        }
                        let st = f.sql_type_tokens();
                        quote! {
                            // A record written before `ALTER TYPE … ADD
                            // FIELD` has fewer values than the type has
                            // fields. The engine reads a missing field as
                            // NULL, and so does this: `Option<T>` is `None`,
                            // any other type reports the NULL as the field
                            // error it is.
                            let #var = ::diesel::turso::union::decode_field::<#st, #ty>(
                                &__it.next().unwrap_or(::diesel::turso::driver::Value::Null),
                            ).map_err(|e| ::diesel::turso::union::DecodeError::Field {
                                variant: #tag,
                                field: #name,
                                message: ::std::string::ToString::to_string(&e),
                            })?;
                        }
                    })
                    .collect::<Vec<_>>();
                let field_builds = fields.iter().map(|f| {
                    let fi = &f.ident;
                    if f.dropped {
                        return quote! { #fi: () };
                    }
                    let var = format_ident!("__field_{}", fi);
                    quote! { #fi: #var }
                });
                quote! {
                    #idx => {
                        let __inner_blob = match __outer {
                            ::diesel::turso::driver::Value::Blob(b) => b,
                            other => return ::std::result::Result::Err(
                                ::diesel::turso::union::DecodeError::TypeMismatch {
                                    expected: concat!("variant ", #tag, " struct BLOB"),
                                    got_kind: ::diesel::turso::union::ValueKind::of(&other),
                                },
                            ),
                        };
                        let __fields = ::diesel::turso::union::decode_record(&__inner_blob)?;
                        // More values than the type has positions is a
                        // record of a newer declaration, and is refused.
                        if __fields.len() > #field_count {
                            return ::std::result::Result::Err(
                                ::diesel::turso::union::DecodeError::FieldCount {
                                    variant: #tag,
                                    expected: #field_count,
                                    got: __fields.len(),
                                },
                            );
                        }
                        let mut __it = __fields.into_iter();
                        #(#per_field)*
                        ::std::result::Result::Ok(#enum_ident::#ident { #(#field_builds),* })
                    }
                }
            }
            VariantShape::BoxedStruct { payload_ty } => quote! {
                #idx => {
                    let __inner_blob = match __outer {
                        ::diesel::turso::driver::Value::Blob(b) => b,
                        other => return ::std::result::Result::Err(
                            ::diesel::turso::union::DecodeError::TypeMismatch {
                                expected: concat!("variant ", #tag, " struct BLOB"),
                                got_kind: ::diesel::turso::union::ValueKind::of(&other),
                            },
                        ),
                    };
                    let __fields = ::diesel::turso::union::decode_record(&__inner_blob)?;
                    let __payload = <#payload_ty as ::diesel::turso::union::UnionStructPayload>
                        ::decode_fields(__fields)?;
                    ::std::result::Result::Ok(
                        #enum_ident::#ident(::std::boxed::Box::new(__payload)),
                    )
                }
            },
        }
    }

    /// The `CREATE TYPE <struct_type> AS STRUCT(…)` this variant needs, or
    /// `None` for a scalar variant (whose UNION entry is a bare storage
    /// class).
    fn emit_struct_decl(&self) -> Option<TokenStream2> {
        let name = &self.struct_type;
        match &self.shape {
            VariantShape::Scalar { .. } => None,
            VariantShape::Struct { fields } => {
                let field_frags = fields.iter().map(|f| f.ddl_entry());
                Some(quote! {
                    {
                        let __fields: ::std::vec::Vec<::std::string::String> =
                            ::std::vec![ #(#field_frags),* ];
                        ::std::format!(
                            "CREATE TYPE {name} AS STRUCT({fields})",
                            name = #name,
                            fields = __fields.join(", "),
                        )
                    }
                })
            }
            VariantShape::BoxedStruct { payload_ty } => Some(quote! {
                {
                    let __fields: ::std::vec::Vec<::std::string::String> =
                        <#payload_ty as ::diesel::turso::union::UnionStructPayload>
                            ::sql_struct_fields()
                            .into_iter()
                            .map(|(n, t)| {
                                // The position of a dropped field has no type.
                                if t.is_empty() {
                                    ::std::string::ToString::to_string(n)
                                } else {
                                    ::std::format!("{n} {t}")
                                }
                            })
                            .collect();
                    ::std::format!(
                        "CREATE TYPE {name} AS STRUCT({fields})",
                        name = #name,
                        fields = __fields.join(", "),
                    )
                }
            }),
        }
    }

    /// This variant's entry in the `AS UNION(…)` list.
    ///
    /// The tag goes in already quoted where Turso would quote it, so that
    /// the text this emits and the text Turso keeps are the same text —
    /// which is what lets `check_declarations` compare them member by
    /// member, and what makes a migration written the other way a reported
    /// drift rather than a silent one.
    fn emit_union_entry(&self) -> TokenStream2 {
        let tag = stored_name(&self.tag);
        match &self.shape {
            VariantShape::Scalar { field } => {
                let st = field.sql_type_tokens();
                quote! {
                    ::std::format!(
                        "{tag} {sql_ty}",
                        tag = #tag,
                        sql_ty = ::diesel::turso::union::ddl_type_name::<#st>(),
                    )
                }
            }
            VariantShape::Struct { .. } | VariantShape::BoxedStruct { .. } => {
                let name = &self.struct_type;
                quote! { ::std::format!("{tag} {name}", tag = #tag, name = #name) }
            }
        }
    }
}

impl ParsedField {
    fn from_syn(f: &syn::Field) -> syn::Result<Self> {
        let attrs = UnionAttrs::parse(&f.attrs)?;
        attrs.reject(&f.attrs, &["sql_type", "dropped"], "a field")?;
        if attrs.dropped {
            let is_unit = matches!(&f.ty, Type::Tuple(tuple) if tuple.elems.is_empty());
            if !is_unit {
                return Err(syn::Error::new_spanned(
                    &f.ty,
                    "UnionSchema: a #[union(dropped)] field marks the position of a field \
                     that `ALTER TYPE ... DROP FIELD` dropped and holds no value, so its \
                     type must be `()`",
                ));
            }
            if attrs.sql_type.is_some() {
                return Err(syn::Error::new_spanned(
                    f,
                    "UnionSchema: a #[union(dropped)] field has no SQL type: remove the \
                     #[union(sql_type = ...)]",
                ));
            }
        }
        Ok(Self {
            ident: f.ident.clone().expect("named field"),
            ty: f.ty.clone(),
            sql_type: attrs.sql_type,
            dropped: attrs.dropped,
        })
    }
}

/// Refuse a field list with no field left, which Turso refuses too: a
/// STRUCT type must have a field that is not `DROPPED`, and `DROP FIELD`
/// never drops the last one.
fn reject_only_dropped(fields: &[ParsedField], spanned: &dyn ToTokens) -> syn::Result<()> {
    if !fields.is_empty() && fields.iter().all(|f| f.dropped) {
        return Err(syn::Error::new_spanned(
            spanned,
            "UnionSchema: every field is #[union(dropped)], and a STRUCT type must keep \
             a field that is not dropped",
        ));
    }
    Ok(())
}

fn emit_create_type_sql(type_name: &str, variants: &[ParsedVariant]) -> TokenStream2 {
    let struct_decls = variants.iter().filter_map(|v| v.emit_struct_decl());
    let union_entries = variants.iter().map(|v| v.emit_union_entry());
    quote! {
        {
            // Deduplicated because several variants may share one struct
            // type — `whatsapp_contact`, `whatsapp_group` and
            // `whatsapp_newsletter` are all `whatsapp_dialog_id` — and
            // running the same CREATE TYPE twice is an error. Two variants
            // naming one type with *different* field lists produce two
            // conflicting statements rather than a silent overwrite, so
            // the golden test sees it.
            let __decls: ::std::vec::Vec<::std::string::String> =
                ::std::vec![ #(#struct_decls),* ];
            let mut __structs: ::std::vec::Vec<::std::string::String> = ::std::vec::Vec::new();
            for __decl in __decls {
                if !__structs.contains(&__decl) {
                    __structs.push(__decl);
                }
            }
            let __variants: ::std::vec::Vec<::std::string::String> =
                ::std::vec![ #(#union_entries),* ];
            let mut __sql = ::std::string::String::new();
            for __decl in &__structs {
                __sql.push_str(__decl);
                __sql.push_str("; ");
            }
            __sql.push_str(&::std::format!(
                "CREATE TYPE {name} AS UNION({variants})",
                name = #type_name,
                variants = __variants.join(", "),
            ));
            __sql
        }
    }
}

// ----- attribute parsing ---------------------------------------------------

/// Everything `#[union(...)]` can say, wherever it is written. Parsed in
/// one pass so a typo'd key is an error once rather than being silently
/// consumed by whichever reader ran first.
#[derive(Default)]
struct UnionAttrs {
    name: Option<String>,
    tag: Option<String>,
    struct_type: Option<String>,
    sql_type: Option<syn::Type>,
    boxed: bool,
    /// `#[union(dropped)]` on a field: the position of a field that
    /// `ALTER TYPE ... DROP FIELD` dropped.
    dropped: bool,
}

impl UnionAttrs {
    fn parse(attrs: &[Attribute]) -> syn::Result<Self> {
        let mut out = Self::default();
        for attr in attrs.iter().filter(|a| a.path().is_ident("union")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("name") {
                    out.name = Some(meta.value()?.parse::<LitStr>()?.value());
                } else if meta.path.is_ident("tag") {
                    out.tag = Some(meta.value()?.parse::<LitStr>()?.value());
                } else if meta.path.is_ident("struct_type") {
                    out.struct_type = Some(meta.value()?.parse::<LitStr>()?.value());
                } else if meta.path.is_ident("sql_type") {
                    out.sql_type = Some(meta.value()?.parse::<Type>()?);
                } else if meta.path.is_ident("boxed") {
                    out.boxed = true;
                } else if meta.path.is_ident("dropped") {
                    out.dropped = true;
                } else {
                    return Err(meta.error(format!("unknown #[union] key: {:?}", meta.path)));
                }
                Ok(())
            })?;
        }
        Ok(out)
    }

    /// Error on any key that is set but not in `allowed` — so
    /// `#[union(name = "…")]` on a variant, which would silently do
    /// nothing, fails the build instead.
    fn reject(&self, attrs: &[Attribute], allowed: &[&str], position: &str) -> syn::Result<()> {
        let set = [
            ("name", self.name.is_some()),
            ("tag", self.tag.is_some()),
            ("struct_type", self.struct_type.is_some()),
            ("sql_type", self.sql_type.is_some()),
            ("boxed", self.boxed),
            ("dropped", self.dropped),
        ];
        for (key, present) in set {
            if present && !allowed.contains(&key) {
                let span = attrs
                    .iter()
                    .find(|a| a.path().is_ident("union"))
                    .map(|a| a.to_token_stream())
                    .unwrap_or_default();
                let written = if matches!(key, "boxed" | "dropped") {
                    key.to_string()
                } else {
                    format!("{key} = …")
                };
                return Err(syn::Error::new_spanned(
                    span,
                    format!("UnionSchema: #[union({written})] is not accepted on {position}"),
                ));
            }
        }
        Ok(())
    }
}

/// If `ty` is `Box<T>` (resolved by path ident, not by full path — matches
/// `std::boxed::Box<T>`, `alloc::boxed::Box<T>`, or a bare `Box<T>`), return
/// the inner `T`. Otherwise `None`.
fn extract_box_inner(ty: &Type) -> Option<Type> {
    let Type::Path(tp) = ty else {
        return None;
    };
    let last = tp.path.segments.last()?;
    if last.ident != "Box" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    for arg in &args.args {
        if let syn::GenericArgument::Type(inner) = arg {
            return Some(inner.clone());
        }
    }
    None
}

pub(crate) fn expand_struct_payload(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let struct_ident = &input.ident;
    let data = match &input.data {
        Data::Struct(DataStruct {
            fields: Fields::Named(named),
            ..
        }) => named,
        _ => {
            return Err(syn::Error::new_spanned(
                &input.ident,
                "UnionStructPayload can only be derived on structs with named fields",
            ));
        }
    };

    let fields: Vec<ParsedField> = data
        .named
        .iter()
        .map(ParsedField::from_syn)
        .collect::<syn::Result<_>>()?;
    reject_only_dropped(&fields, &input.ident)?;

    let field_name_lits: Vec<String> = fields.iter().map(|f| f.listed_name()).collect();
    let field_count = fields.len();
    let struct_name_lit = struct_ident.to_string();

    let encode_pushes = fields.iter().map(|f| {
        let fi = &f.ident;
        if f.dropped {
            // The engine's own writers put NULL at a dropped position.
            return quote! { __out.push(::diesel::turso::driver::Value::Null); };
        }
        let st = f.sql_type_tokens();
        quote! {
            __out.push(::diesel::turso::union::encode_field::<#st, _>(&self.#fi)?);
        }
    });

    let decode_fields = fields.iter().map(|f| {
        let fi = &f.ident;
        let ty = &f.ty;
        let name = fi.to_string();
        let var = format_ident!("__field_{}", fi);
        if f.dropped {
            // Whatever an old row still holds there is not ours to read.
            return quote! {
                let _ = __it.next();
            };
        }
        let st = f.sql_type_tokens();
        quote! {
            // A record written before `ALTER TYPE ... ADD FIELD` is shorter
            // than the type: the engine reads the missing field as NULL, and
            // so does this. `Option<T>` takes it as `None`; any other type
            // reports the NULL as the field error it is.
            let #var = ::diesel::turso::union::decode_field::<#st, #ty>(
                &__it.next().unwrap_or(::diesel::turso::driver::Value::Null),
            ).map_err(|e| ::diesel::turso::union::DecodeError::Field {
                variant: #struct_name_lit,
                field: #name,
                message: ::std::string::ToString::to_string(&e),
            })?;
        }
    });
    let decode_builds = fields.iter().map(|f| {
        let fi = &f.ident;
        if f.dropped {
            return quote! { #fi: () };
        }
        let var = format_ident!("__field_{}", fi);
        quote! { #fi: #var }
    });

    let sql_rows = fields.iter().map(|f| {
        if f.dropped {
            return quote! { ("DROPPED", "") };
        }
        let st = f.sql_type_tokens();
        let name = f.stored_name();
        quote! { (#name, ::diesel::turso::union::ddl_type_name::<#st>()) }
    });

    let identifiers = emit_payload_identifier_module(&input.vis, struct_ident, &fields);

    Ok(quote! {
        #identifiers

        // The payload type doubles as the composite marker its fields are
        // typed against — see `emit_payload_identifier_module`.
        impl ::diesel::turso::union::CompositeShape for #struct_ident {
            const FIELD_NAMES: &'static [&'static str] =
                <Self as ::diesel::turso::union::UnionStructPayload>::FIELD_NAMES;
        }

        impl ::diesel::turso::union::UnionStructPayload for #struct_ident {
            const FIELD_NAMES: &'static [&'static str] = &[ #(#field_name_lits),* ];

            fn sql_struct_fields() -> ::std::vec::Vec<(&'static str, &'static str)> {
                ::std::vec![ #(#sql_rows),* ]
            }

            fn encode_fields(
                &self,
            ) -> ::diesel::turso::union::EncodeResult<::std::vec::Vec<::diesel::turso::driver::Value>> {
                let mut __out: ::std::vec::Vec<::diesel::turso::driver::Value> =
                    ::std::vec::Vec::with_capacity(#field_count);
                #(#encode_pushes)*
                ::std::result::Result::Ok(__out)
            }

            fn decode_fields(
                __values: ::std::vec::Vec<::diesel::turso::driver::Value>,
            ) -> ::std::result::Result<Self, ::diesel::turso::union::DecodeError> {
                // More values than the type has positions is still a
                // mismatch; fewer is a row from before a field was added.
                if __values.len() > #field_count {
                    return ::std::result::Result::Err(
                        ::diesel::turso::union::DecodeError::FieldCount {
                            variant: #struct_name_lit,
                            expected: #field_count,
                            got: __values.len(),
                        },
                    );
                }
                let mut __it = __values.into_iter();
                #(#decode_fields)*
                ::std::result::Result::Ok(Self { #(#decode_builds),* })
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::stored_name;

    /// Every case here was read off a real `:memory:` Turso: create the
    /// type, then ask `sqlite_turso_types` what it kept and `union_tag`
    /// what it answers. The rule is stated in [`stored_name`]; this is the
    /// evidence for it, so that a Turso bump which changes the rule fails
    /// here rather than in whichever query happens to name a variant.
    #[test]
    fn a_name_is_stored_as_turso_would_requote_it() {
        // The overwhelming case, and the one that must not move: an
        // ordinary identifier is stored exactly as written, whatever its
        // case. Every union tag in the app is one of these.
        for plain in ["telegram", "Telegram", "TELEGRAM", "naive", "_x", "x1"] {
            assert_eq!(stored_name(plain), plain);
        }

        // Keywords are quoted, and case does not save them.
        assert_eq!(stored_name("first"), r#""first""#);
        assert_eq!(stored_name("FIRST"), r#""FIRST""#);
        assert_eq!(stored_name("key"), r#""key""#);
        assert_eq!(stored_name("end"), r#""end""#);
        assert_eq!(stored_name("window"), r#""window""#);

        // Storage-class words lex as `TK_TYPE`, not as keywords, so they
        // are *not* quoted — which is why this asks the lexer rather than
        // matching a hand-written list of "SQL words".
        for type_word in ["text", "int", "blob", "real", "any", "value"] {
            assert_eq!(stored_name(type_word), type_word);
        }

        // Quoted for reasons other than keyword-ness. A tag has to be a
        // Rust identifier, so only the non-ASCII case is reachable through
        // the derive; the rest are here because the rule has them and a
        // hand-written `UnionSchema` could hit them.
        assert_eq!(stored_name("naïve"), "\"naïve\"");
        assert_eq!(stored_name("a-b"), r#""a-b""#);
        assert_eq!(stored_name("has space"), r#""has space""#);
        assert_eq!(stored_name("1abc"), r#""1abc""#);
        assert_eq!(stored_name(""), r#""""#);
        assert_eq!(stored_name("we\"ird"), r#""we""ird""#);
    }

    /// The one character `stored_name` cannot make safe, because the string
    /// it returns lands inside a *single*-quoted SQL literal and its escaping
    /// is the double-quote rule. See [`super::reject_apostrophe`].
    ///
    /// Note what `stored_name` does with it: it quotes, because `'` is
    /// outside `[A-Za-z0-9_]`, and leaves the apostrophe alone — so the
    /// rendering would be `union_extract(col, '"it's"')`, which ends the
    /// literal three characters early. The derive has to refuse it before
    /// that.
    #[test]
    fn an_apostrophe_in_a_tag_is_refused_at_derive_time() {
        assert_eq!(
            stored_name("it's"),
            "\"it's\"",
            "stored_name escapes for the DDL, which does nothing for the \
             single-quoted context the tag is also pushed into"
        );

        let err = expand(
            r#"
            enum K {
                #[union(tag = "it's")]
                A(i64),
            }
            "#,
        )
        .expect_err("a tag with an apostrophe has to be refused");
        let message = err.to_string();
        assert!(
            message.contains("apostrophe") && message.contains("union_extract"),
            "the diagnostic has to name the real reason rather than leaving a \
             parse error for the first query to hit. Got: {message}"
        );
    }

    /// The default path and the attribute path both go through the check, and
    /// an ordinary tag is untouched by it.
    #[test]
    fn an_ordinary_tag_still_expands() {
        expand(
            r#"
            enum K {
                Telegram { chat_id: i64 },
                #[union(tag = "whatsapp")]
                WhatsApp(i64),
            }
            "#,
        )
        .expect("a union with ordinary tags expands");
    }

    /// `#[union(dropped)]` holds the position of a dropped field, on a
    /// field of a struct variant and of a payload, and nowhere else.
    #[test]
    fn a_dropped_field_expands_where_a_struct_has_fields() {
        let tokens = expand(
            r#"
            enum K {
                Telegram { chat_id: i64, #[union(dropped)] photo_id: (), hash: Option<i64> },
            }
            "#,
        )
        .expect("a struct variant with a dropped field expands")
        .to_string();
        assert!(
            tokens.contains("\"DROPPED\""),
            "the DDL names the tombstone"
        );
        // No identifier and no SQL type alias for the tombstone, and the
        // field after it keeps position 2.
        assert!(!tokens.contains("__sql_telegram_photo_id"), "{tokens}");
        assert!(tokens.contains("__sql_telegram_hash"), "{tokens}");
        assert!(tokens.contains("const INDEX : usize = 2usize"), "{tokens}");
        assert!(!tokens.contains("const INDEX : usize = 1usize"), "{tokens}");

        let tokens = expand_payload(
            r#"
            struct P { #[union(dropped)] old: (), chat_id: i64 }
            "#,
        )
        .expect("a payload with a dropped field expands")
        .to_string();
        assert!(tokens.contains("(\"DROPPED\" , \"\")"), "{tokens}");
        assert!(tokens.contains("const INDEX : usize = 1usize"), "{tokens}");
        assert!(!tokens.contains("const INDEX : usize = 0usize"), "{tokens}");
    }

    /// Each misuse of `#[union(dropped)]` is a compile error that says what
    /// to write instead.
    #[test]
    fn a_misused_dropped_marker_is_refused_at_derive_time() {
        // A tombstone holds no value, so a type other than `()` would be a
        // field the row can never fill.
        for src in [
            "enum K { A { #[union(dropped)] old: i64, b: i64 } }",
            "enum K { A { #[union(dropped)] old: Option<String>, b: i64 } }",
            "enum K { A { #[union(dropped)] old: ((),), b: i64 } }",
        ] {
            let message = expand(src).expect_err(src).to_string();
            assert!(message.contains("must be `()`"), "{src}: {message}");
        }
        let message = expand_payload("struct P { #[union(dropped)] old: String, b: i64 }")
            .expect_err("a payload tombstone with a type")
            .to_string();
        assert!(message.contains("must be `()`"), "{message}");

        // It has no SQL type either.
        let message = expand(
            "enum K { A { #[union(dropped, sql_type = diesel::sql_types::Text)] old: (), b: i64 } }",
        )
        .expect_err("a tombstone with a sql_type")
        .to_string();
        assert!(message.contains("has no SQL type"), "{message}");

        // A struct of tombstones only is a type Turso refuses to declare.
        let message =
            expand("enum K { A { #[union(dropped)] old: (), #[union(dropped)] older: () } }")
                .expect_err("every field dropped")
                .to_string();
        assert!(
            message.contains("every field is #[union(dropped)]"),
            "{message}"
        );
        let message = expand_payload("struct P { #[union(dropped)] old: () }")
            .expect_err("every payload field dropped")
            .to_string();
        assert!(
            message.contains("every field is #[union(dropped)]"),
            "{message}"
        );

        // And it is a property of a struct's field: not of a variant, of a
        // scalar variant's value, of a boxed variant, or of the enum.
        for (src, position) in [
            ("enum K { #[union(dropped)] A { b: i64 } }", "a variant"),
            ("enum K { #[union(dropped)] A(i64) }", "a variant"),
            ("enum K { #[union(boxed, dropped)] A(Box<P>) }", "a variant"),
            (
                "enum K { A(#[union(dropped)] ()) }",
                "the value of a scalar variant",
            ),
            ("#[union(dropped)] enum K { A(i64) }", "the enum"),
        ] {
            let message = expand(src).expect_err(src).to_string();
            assert!(
                message.contains("#[union(dropped)] is not accepted on")
                    && message.contains(position),
                "{src}: {message}"
            );
        }
    }

    fn expand_payload(src: &str) -> syn::Result<proc_macro2::TokenStream> {
        let input: syn::DeriveInput = syn::parse_str(src).expect("test input parses");
        super::expand_struct_payload(&input)
    }

    fn expand(src: &str) -> syn::Result<proc_macro2::TokenStream> {
        let input: syn::DeriveInput = syn::parse_str(src).expect("test input parses");
        super::expand_union_schema(&input)
    }
}
