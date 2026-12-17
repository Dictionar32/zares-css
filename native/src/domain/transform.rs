use napi_derive::napi;
use once_cell::sync::Lazy;
use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use smallvec::SmallVec;

pub type VariantList = SmallVec<[crate::domain::variant::Variant; 4]>;

use crate::ast_optimizer;
pub(crate) use crate::domain::transform_components::{
    build_metadata_json, parse_subcomponent_blocks,
};
use crate::domain::transform_components::{
    delete_dynamic_props_line, dynamic_style_assign_line, render_compound_component,
    render_static_component,
};
pub use crate::domain::transform_parser::{normalise_classes, parse_classes_inner};
use crate::shared::utils::{serde_json_string, short_hash};

static RE_TEMPLATE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\btw\.(server\.)?(\w+)`((?:[^`\\]|\\.)*)`").unwrap());
static RE_WRAP: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\btw\((\w+)\)`((?:[^`\\]|\\.)*)`").unwrap());
static RE_COMP_NAME: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)(?:const|let|var)\s+(\w+)\s*=\s*tw\.(?:server\.)?\w+`").unwrap());
static RE_INTERACTIVE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\b(hover:|focus:|active:|group-hover:|peer-|on[A-Z]|useState|useEffect|useRef)\b")
        .unwrap()
});
// Captures the brace contents of `import { ... } from "zares-css"`
// so STEP 4 (below) can check each named specifier individually instead of
// an all-or-nothing `tw`-only check.
static RE_IMPORT_LINE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"import\s*\{([^}]*)\}\s*from\s*["']tailwind-styled-v4["'];?\n?"#).unwrap()
});
// STEP 3 — object config syntax: tw.tag({ base, variants, sizes, states })
static RE_OBJ_CONFIG_START: Lazy<Regex> = Lazy::new(|| Regex::new(r"\btw\.(\w+)\s*\(").unwrap());
static RE_OBJ_COMP_NAME: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?m)(?:const|let|var)\s+(\w+)\s*=\s*tw\.\w+\s*\(").unwrap());
// Chain yang nempel LANGSUNG di backtick penutup template literal, sebelum nama
// RE_CHAIN_SKIP: chain methods yang butuh full createComponent runtime —
// TIDAK bisa di-static-replace karena forwardRef gak punya method ini.
// .extend()       → butuh base + config + twMerge
// .withVariants() → butuh config object
// .animate()      → async, butuh AnimateOptions
static RE_CHAIN_SKIP: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^\s*\.\s*(?:extend|withVariants|animate)\s*[(<]").unwrap()
});

// RE_CHAIN_WITH_SUB: .withSub<...>() — runtime-nya pure no-op (() => component),
// jadi AMAN di-static-replace. Compiler tetap emit `.withSub()` call di output
// (tanpa generic args — Rust gak perlu parse TS generics) karena runtime-nya
// hanya return component itu sendiri, dan kita attach method itu ke forwardRef.
static RE_CHAIN_WITH_SUB: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^\s*\.\s*withSub\s*[(<]").unwrap()
});

/// Cek apakah chain setelah `end_pos` adalah .extend/.withVariants/.animate —
/// method yang butuh full createComponent runtime, sehingga static replacement
/// harus di-skip sepenuhnya.
fn must_skip_chain(source: &str, end_pos: usize) -> bool {
    source
        .get(end_pos..)
        .map(|rest| RE_CHAIN_SKIP.is_match(rest))
        .unwrap_or(false)
}

/// Cek apakah chain setelah `end_pos` adalah .withSub<...>() — no-op runtime,
/// static replacement AMAN tapi perlu emit withSub() call di output.
fn has_with_sub_chain(source: &str, end_pos: usize) -> bool {
    source
        .get(end_pos..)
        .map(|rest| RE_CHAIN_WITH_SUB.is_match(rest))
        .unwrap_or(false)
}
/// Matches key: `...`, key: "...", or key: '...' — captures the string value in group 2/3/4.
static RE_FLAT_STRING: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(\w[\w-]*)\s*:\s*(?:`([^`]*)`|"([^"]*)"|'([^']*)')"#).unwrap()
});

// ─────────────────────────────────────────────────────────────────────────────
// Types exposed to N-API
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Serialize, Deserialize)]
pub struct ParsedClass {
    pub raw: String,
    pub base: String,
    pub prefix: String,
    pub value: String,
    pub variants: VariantList,
    pub variants_str: Vec<String>,
    pub modifier_type: Option<String>,
    pub modifier_value: Option<String>,
    pub is_arbitrary: bool,
    pub arbitrary_declaration: Option<String>,
}

impl Clone for ParsedClass {
    fn clone(&self) -> Self {
        Self {
            raw: self.raw.clone(),
            base: self.base.clone(),
            prefix: self.prefix.clone(),
            value: self.value.clone(),
            variants: self.variants.clone(),
            variants_str: self.variants_str.clone(),
            modifier_type: self.modifier_type.clone(),
            modifier_value: self.modifier_value.clone(),
            is_arbitrary: self.is_arbitrary,
            arbitrary_declaration: self.arbitrary_declaration.clone(),
        }
    }
}

impl ParsedClass {
    /// Create a new ParsedClass with Variant enum
    pub fn new(
        raw: String,
        variants: VariantList,
        prefix: String,
        value: String,
        modifier: Option<String>,
        is_arbitrary: bool,
        arbitrary_declaration: Option<String>,
    ) -> Self {
        let (modifier_type, modifier_value) = if let Some(mod_str) = modifier {
            let parts: Vec<&str> = mod_str.splitn(2, '/').collect();
            if parts.len() == 2 {
                (Some(parts[0].to_string()), Some(parts[1].to_string()))
            } else {
                (Some(mod_str), None)
            }
        } else {
            (None, None)
        };

        // Convert variants to string for serialization
        let variants_str = variants.iter()
            .map(|v| format!("{:?}", v))
            .collect();

        Self {
            raw,
            base: prefix.clone(),
            prefix,
            value,
            variants,
            variants_str,
            modifier_type,
            modifier_value,
            is_arbitrary,
            arbitrary_declaration,
        }
    }

    /// Check if this parsed class is valid
    pub fn is_valid(&self) -> bool {
        !self.raw.is_empty() && (!self.prefix.is_empty() || self.is_arbitrary)
    }
}

#[napi(object)]
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct SubComponent {
    pub name: String,
    pub tag: String,
    pub classes: String,
    pub scoped_class: String,
}

#[napi(object)]
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct TransformResult {
    pub code: String,
    pub classes: Vec<String>,
    pub changed: bool,
    pub rsc_json: Option<String>,
    pub metadata_json: Option<String>,
    /// Mode 2: CSS rules generated for `${...}` (arbitrary-value dynamic) tokens,
    /// e.g. `.tw-Card-color { background-color: var(--Card-color, transparent); }`.
    /// None if no dynamic tokens were found in this file.
    pub dynamic_css_json: Option<String>,
}

#[napi(object)]
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct RscAnalysis {
    pub is_server: bool,
    pub needs_client_directive: bool,
    pub client_reasons: Vec<String>,
    /// QA #3: Pattern-level detail untuk debugging dan devtools
    pub detected_patterns: Vec<String>,
    /// QA #3: Confidence score 0-100 (100 = explicit directive found)
    pub confidence: u32,
}

// ─────────────────────────────────────────────────────────────────────────────

// ─────────────────────────────────────────────────────────────────────────────
// Mode 2 — "Engine Sadar dari Awal": arbitrary-value `${...}` tokens become
// CSS Variables at build time instead of being skipped / baked as garbage.
// ─────────────────────────────────────────────────────────────────────────────

/// Matches a single class token that is ENTIRELY a dynamic arbitrary value,
/// e.g. `bg-[${color}]`, `text-[${titleColor}]`, `border-t-[${x}]`,
/// `translate-x-[${x}]`. Prefix allows internal hyphens (`border-t`, `min-w`,
/// `translate-x`, `skew-x`) since Tailwind v4 has many multi-word utility
/// names. Mixed tokens (static prefix glued to a partial `${}`) are
/// intentionally not matched — those are almost certainly not valid
/// Tailwind arbitrary-value syntax to begin with.
static RE_DYNAMIC_TOKEN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^([a-zA-Z]+(?:-[a-zA-Z]+)*)-\[\$\{\s*([A-Za-z0-9_.]+)\s*\}\]$").unwrap());

/// Matches Tailwind's **explicit arbitrary-property** syntax with a dynamic
/// value: `[font-size:${x}]`, `[color:${x}]`, `[mask-type:${x}]`. This is for
/// properties Tailwind has no utility for at all — see "Arbitrary properties"
/// in the Tailwind docs. No prefix→property table lookup needed at all here:
/// the property name IS what's written.
static RE_DYNAMIC_ARBITRARY_PROPERTY: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^\[([a-zA-Z-]+):\$\{\s*([A-Za-z0-9_.]+)\s*\}\]$").unwrap()
});

/// Matches Tailwind's **own official disambiguation syntax** — a CSS data-type
/// hint inside parens — documented under "Resolving ambiguities":
/// `text-(length:${x})` → font-size, `text-(color:${x})` → color. This is the
/// *correct*, framework-native answer to prefixes like `text-` that map to
/// different properties depending on the value's shape (confirmed against
/// live tailwindcss.com docs, v4.3, 2026).
static RE_DYNAMIC_HINT_PARENS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^([a-zA-Z]+(?:-[a-zA-Z]+)*)-\(([a-zA-Z]+):\$\{\s*([A-Za-z0-9_.]+)\s*\}\)$").unwrap()
});

/// Same idea as `RE_DYNAMIC_HINT_PARENS` but with the older (Tailwind v3)
/// bracket form: `text-[length:${x}]`. Kept for projects still on the v3-style
/// convention — Tailwind v4 prefers the parens form above.
static RE_DYNAMIC_HINT_BRACKETS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^([a-zA-Z]+(?:-[a-zA-Z]+)*)-\[([a-zA-Z]+):\$\{\s*([A-Za-z0-9_.]+)\s*\}\]$").unwrap()
});

fn sanitize_ident(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect()
}

/// Resolve a (prefix, CSS-data-type hint) pair to a concrete CSS property,
/// mirroring Tailwind's own "Resolving ambiguities" table. Only `text-` has a
/// documented real-world collision (font-size vs color) — other prefixes fall
/// back to `dynamic_prop_for_prefix`, ignoring the hint, if the combo isn't
/// one of the known ambiguous ones.
fn hinted_property_for(prefix: &str, hint: &str) -> &'static str {
    match (prefix, hint) {
        ("text", "length") => "font-size",
        ("text", "color") => "color",
        _ => dynamic_prop_for_prefix(prefix),
    }
}

/// Best-effort prefix → CSS property mapping for dynamic arbitrary values.
/// Covers Tailwind v4's documented utility categories (confirmed against
/// official Tailwind docs, 2026): spacing, sizing, position/inset, transforms,
/// and the "color utilities" family (bg/text/border/outline/ring/accent/fill/stroke
/// — see https://tailwindcss.com/docs/colors#using-color-utilities).
///
/// `text` is intentionally resolved as `color` (Tailwind's own most common use
/// of a bare `text-[...]` arbitrary value in dynamic-theming contexts). This
/// diverges on purpose from the *static* atomic engine's `tw_property_map`
/// (`application::atomic.rs`), which resolves `text` → `font-size` — that
/// engine handles bare utilities like `text-sm`/`text-lg` where font-size is
/// the overwhelmingly common case; this one handles `text-[${x}]` dynamic
/// bindings, where color is overwhelmingly the common case (theming). Two
/// different problems, two different defaults — not a bug, see docs/DYNAMIC_PROPS.md.
/// If you need font-size instead, use Tailwind's own disambiguation syntax:
/// `text-(length:${x})` — see `RE_DYNAMIC_HINT_PARENS` above.
fn dynamic_prop_for_prefix(prefix: &str) -> &'static str {
    match prefix {
        // ── Color utilities (Tailwind's own category grouping) ──
        "bg" => "background-color",
        "text" => "color",
        "border" => "border-color",
        "border-t" => "border-top-color",
        "border-r" => "border-right-color",
        "border-b" => "border-bottom-color",
        "border-l" => "border-left-color",
        "outline" => "outline-color",
        "ring" => "--tw-ring-color",
        "accent" => "accent-color",
        "caret" => "caret-color",
        "decoration" => "text-decoration-color",
        "divide" => "border-color",
        "fill" => "fill",
        "stroke" => "stroke",

        // ── Spacing ──
        "p" => "padding",
        "px" => "padding-inline",
        "py" => "padding-block",
        "pt" => "padding-top",
        "pb" => "padding-bottom",
        "pl" => "padding-left",
        "pr" => "padding-right",
        "m" => "margin",
        "mx" => "margin-inline",
        "my" => "margin-block",
        "mt" => "margin-top",
        "mb" => "margin-bottom",
        "ml" => "margin-left",
        "mr" => "margin-right",
        "gap" => "gap",

        // ── Sizing ──
        "w" => "width",
        "h" => "height",
        "min-w" => "min-width",
        "max-w" => "max-width",
        "min-h" => "min-height",
        "max-h" => "max-height",
        "size" => "width", // Tailwind's `size-*` sets both width+height; we can only bind one property per var, width is the more common intent

        // ── Position / inset ──
        "top" => "top",
        "right" => "right",
        "bottom" => "bottom",
        "left" => "left",
        "inset" => "inset",
        "z" => "z-index",

        // ── Transforms ──
        "translate-x" => "--tw-translate-x",
        "translate-y" => "--tw-translate-y",
        "scale" => "--tw-scale-x", // Tailwind splits scale-x/scale-y internally; plain `scale` needs both — see limitation notes
        "rotate" => "rotate",
        "skew-x" => "--tw-skew-x",
        "skew-y" => "--tw-skew-y",

        // ── Typography ──
        "tracking" => "letter-spacing",
        "leading" => "line-height",
        "indent" => "text-indent",

        // ── Effects / misc ──
        "rounded" => "border-radius",
        "opacity" => "opacity",
        "shadow" => "--tw-shadow-color",
        "blur" => "--tw-blur",

        _ => "unset", // unknown prefix — still emit a var, but don't guess a property; use the hint or arbitrary-property syntax instead
    }
}

fn dynamic_fallback_for(prop: &str) -> &'static str {
    match prop {
        "background-color" | "border-color" | "border-top-color" | "border-right-color"
        | "border-bottom-color" | "border-left-color" | "outline-color" | "--tw-ring-color"
        | "fill" | "stroke" | "--tw-shadow-color" => "transparent",
        "color" | "accent-color" | "caret-color" | "text-decoration-color" => "inherit",
        "padding" | "padding-inline" | "padding-block" | "padding-top" | "padding-bottom"
        | "padding-left" | "padding-right" | "margin" | "margin-inline" | "margin-block"
        | "margin-top" | "margin-bottom" | "margin-left" | "margin-right" | "gap"
        | "border-radius" | "z-index" | "top" | "right" | "bottom" | "left" | "inset"
        | "--tw-translate-x" | "--tw-translate-y" | "rotate" | "--tw-skew-x" | "--tw-skew-y"
        | "text-indent" => "0",
        "width" | "height" | "min-width" | "max-width" | "min-height" | "max-height" => "auto",
        "opacity" => "1",
        "font-size" | "line-height" | "letter-spacing" => "inherit",
        "--tw-scale-x" | "--tw-scale-y" => "1",
        "--tw-blur" => "0",
        _ => "initial",
    }
}

/// Convert one dynamic token into a scoped static class name + its generated
/// CSS rule + the raw source expression. Tries forms, in order:
///   1. `[property:${expr}]`     — arbitrary property Tailwind has no utility for.
///   2. `prefix-(hint:${expr})`  — Tailwind's own ambiguity-resolution hint (v4 parens).
///   3. `prefix-[hint:${expr}]`  — same hint, older v3 bracket form.
///   4. `prefix-[${expr}]`      — plain prefix, resolved via `dynamic_prop_for_prefix`.
/// `comp` is the component name, `sub` an optional sub-component name — both
/// feed the CSS Variable naming so `--Card-bg` and `--Card-header-titleColor`
/// don't collide across components/sub-parts.
fn parse_dynamic_token(token: &str, comp: &str, sub: Option<&str>) -> Option<(String, String, String)> {
    let (prop, raw_expr): (String, String) =
        if let Some(cap) = RE_DYNAMIC_ARBITRARY_PROPERTY.captures(token) {
            (cap[1].to_string(), cap[2].to_string())
        } else if let Some(cap) = RE_DYNAMIC_HINT_PARENS.captures(token) {
            (hinted_property_for(&cap[1], &cap[2]).to_string(), cap[3].to_string())
        } else if let Some(cap) = RE_DYNAMIC_HINT_BRACKETS.captures(token) {
            (hinted_property_for(&cap[1], &cap[2]).to_string(), cap[3].to_string())
        } else if let Some(cap) = RE_DYNAMIC_TOKEN.captures(token) {
            (dynamic_prop_for_prefix(&cap[1]).to_string(), cap[2].to_string())
        } else {
            return None;
        };

    let expr = sanitize_ident(&raw_expr);
    let fallback = dynamic_fallback_for(&prop);
    let scope = sub.map(|s| format!("-{}", s)).unwrap_or_default();
    let var_name = format!("--{}{}-{}", comp, scope, expr);
    let class_name = format!("tw-{}{}-{}", comp, scope, expr);
    let css_rule = format!(".{} {{ {}: var({}, {}); }}", class_name, prop, var_name, fallback);

    Some((class_name, css_rule, raw_expr))
}

/// Check if template content contains dynamic expressions that couldn't be
/// resolved into static class tokens. If the original content has `${` but
/// the resolved content still has `${`, it means there are unparseable JS
/// expressions (e.g. arrow functions) and the template must be skipped.
fn has_unparseable_dynamic_expressions(original: &str, resolved: &str) -> bool {
    original.contains("${") && resolved.contains("${")
}

/// Process a raw (pre-normalised) class string: static tokens pass through
/// untouched, dynamic `${...}` tokens are rewritten into their scoped class
/// name; their generated CSS rule is pushed into `out_css`, and their
/// `(source_prop_name, css_var_name)` pair is pushed into `out_props` — this
/// is what powers Approach 3 (auto-generated component props, see README §3.5).
fn resolve_dynamic_classes(
    raw: &str,
    comp: &str,
    sub: Option<&str>,
    out_css: &mut Vec<String>,
    out_props: &mut Vec<(String, String)>,
) -> String {
    if !raw.contains("${") {
        return raw.to_string();
    }
    raw.split_whitespace()
        .map(|tok| match parse_dynamic_token(tok, comp, sub) {
            Some((class_name, css_rule, source)) => {
                out_css.push(css_rule);
                let var_name = format!(
                    "--{}{}-{}",
                    comp,
                    sub.map(|s| format!("-{}", s)).unwrap_or_default(),
                    sanitize_ident(&source)
                );
                out_props.push((source, var_name));
                class_name
            }
            None => tok.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ─────────────────────────────────────────────────────────────────────────────
// Object config helpers (STEP 3)
// ─────────────────────────────────────────────────────────────────────────────

/// Find the matching `)` for a `(` at `start`, respecting backtick strings.
fn find_matching_paren_from(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = start;
    let mut in_backtick = false;
    while i < bytes.len() {
        if in_backtick {
            if bytes[i] == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'`' => in_backtick = true,
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Extract the inner content of `{...}` where `inner_start` is the index
/// immediately after the opening `{`.  Respects nested braces and backtick strings.
fn extract_brace_inner(content: &str, inner_start: usize) -> Option<&str> {
    let s = &content[inner_start..];
    let bytes = s.as_bytes();
    let mut depth = 1i32;
    let mut i = 0;
    let mut in_backtick = false;
    while i < bytes.len() {
        if in_backtick {
            if bytes[i] == b'`' {
                in_backtick = false;
            }
            i += 1;
            continue;
        }
        match bytes[i] {
            b'`' => in_backtick = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[..i]);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Extract the string value for `key: \`...\``, `key: "..."`, or `key: '...'` inside an object literal.
fn extract_string_for_key(content: &str, key: &str) -> Option<String> {
    let search = format!("{}:", key);
    let pos = content.find(&search)?;
    let after = content[pos + search.len()..].trim_start();
    let (delim, inner) = if after.starts_with('`') {
        ('`', &after[1..])
    } else if after.starts_with('"') {
        ('"', &after[1..])
    } else if after.starts_with('\'') {
        ('\'', &after[1..])
    } else {
        return None;
    };
    let end = inner.find(delim)?;
    Some(inner[..end].to_string())
}

/// Return the inner content of `key: { ... }` inside an object literal.
fn find_obj_section<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let search = format!("{}:", key);
    let key_pos = content.find(&search)?;
    let after_colon = &content[key_pos + search.len()..];
    let ws_len = after_colon.len() - after_colon.trim_start().len();
    let trimmed = after_colon.trim_start();
    if !trimmed.starts_with('{') {
        return None;
    }
    let abs_after_brace = key_pos + search.len() + ws_len + 1; // +1 skips `{`
    extract_brace_inner(content, abs_after_brace)
}

static RE_CFG_COMMENT: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)/\*.*?\*/|//[^\n]*").unwrap());
static RE_CFG_STRING: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)`[^`]*`|"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'"#).unwrap()
});
static RE_CFG_SCALAR: Lazy<Regex> =
    Lazy::new(|| Regex::new(r":\s*(?:true|false|null|-?\d+(?:\.\d+)?)\b").unwrap());
static RE_CFG_IDENT: Lazy<Regex> = Lazy::new(|| Regex::new(r"[A-Za-z_$][\w$]*").unwrap());

/// `true` jika isi config `tw.tag({ ... })` memuat nilai yang BUKAN literal: nama variabel
/// (`base: fieldStyle`), pemanggilan/penggabungan (`base: a + " x"`), spread (`...shared`),
/// atau properti shorthand (`{ base, states }`).
///
/// Transform ini membaca config sebagai teks dan hanya memahami string literal. Nilai
/// non-literal tidak bisa dievaluasi di sini, jadi bagian itu terbuang diam-diam
/// (`base: fieldStyle` menghasilkan `_cls = [""]`). Komponen seperti itu harus dilewati
/// dan diserahkan ke runtime JS, yang mengevaluasi variabelnya.
///
/// String literal, komentar, serta nilai boolean/angka/null dibuang lebih dulu; sisa
/// identifier yang tidak diikuti `:` (bukan key) berarti ada nilai non-literal.
fn config_has_non_literal_values(config: &str) -> bool {
    let no_comments = RE_CFG_COMMENT.replace_all(config, " ");
    let no_strings = RE_CFG_STRING.replace_all(&no_comments, "\"\"");
    let cleaned = RE_CFG_SCALAR.replace_all(&no_strings, ":");
    for m in RE_CFG_IDENT.find_iter(&cleaned) {
        let next = cleaned[m.end()..].trim_start().chars().next();
        if next != Some(':') {
            return true;
        }
    }
    false
}

/// Hapus seluruh blok `key: { ... }` dari sebuah object literal dan kembalikan sisanya.
///
/// Dipakai untuk membaca field tingkat-atas komponen induk (`base`, `variants`,
/// `defaultVariants`, `sizes`, `states`) tanpa ikut menyisir isi `sub`. Tanpa ini,
/// `variants:` / `base:` milik sebuah sub bisa terbaca sebagai milik induk.
/// `key` hanya cocok bila didahului awal string, spasi, koma, atau `{`.
fn remove_obj_section(content: &str, key: &str) -> String {
    let search = format!("{}:", key);
    let bytes = content.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = content[from..].find(&search) {
        let pos = from + rel;
        let prev_ok = pos == 0 || matches!(bytes[pos - 1], b' ' | b'\n' | b'\t' | b'\r' | b',' | b'{');
        if prev_ok {
            let after = &content[pos + search.len()..];
            let trimmed = after.trim_start();
            if trimmed.starts_with('{') {
                let ws_len = after.len() - trimmed.len();
                let inner_start = pos + search.len() + ws_len + 1; // +1 melewati `{`
                if let Some(inner) = extract_brace_inner(content, inner_start) {
                    let end = (inner_start + inner.len() + 1).min(content.len()); // +1 untuk `}`
                    return format!("{}{}", &content[..pos], &content[end..]);
                }
            }
        }
        from = pos + search.len();
    }
    content.to_string()
}

/// Parse `{ key: \`classes\` }` (or regular quotes) → HashMap<key, normalised classes>.
fn parse_flat_string_map(content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for cap in RE_FLAT_STRING.captures_iter(content) {
        // group 2 = backtick, 3 = double-quote, 4 = single-quote
        let value = cap.get(2).or(cap.get(3)).or(cap.get(4))
            .map(|m| m.as_str())
            .unwrap_or("");
        let classes = normalise_classes(value).join(" ");
        map.insert(cap[1].to_string(), classes);
    }
    map
}

/// Parse `{ outerKey: { innerKey: \`classes\` } }` (or regular quotes) → nested HashMap.
fn parse_nested_string_map(content: &str) -> HashMap<String, HashMap<String, String>> {
    let mut result = HashMap::new();
    // Walk top-level keys manually to find nested blocks.
    let re_key = Regex::new(r"(\w[\w-]*)\s*:\s*\{").expect("parse_nested_string_map regex");
    let mut search_from = 0usize;
    loop {
        let slice = &content[search_from..];
        let cap = match re_key.captures(slice) {
            Some(c) => c,
            None => break,
        };
        let outer_key = cap[1].to_string();
        let rel_end = cap.get(0).unwrap().end(); // position right after `{`
        let abs_inner_start = search_from + rel_end;
        match extract_brace_inner(content, abs_inner_start) {
            Some(inner) => {
                let flat = parse_flat_string_map(inner);
                let inner_len = inner.len();
                result.insert(outer_key, flat);
                search_from = abs_inner_start + inner_len + 1; // +1 for `}`
            }
            None => break,
        }
    }
    result
}

/// A single sub-component entry: `header: { tag: "header", base: \`...\` }`
struct SubEntry {
    tag: String,
    base: String,
    /// `variants: { name: { value: "classes" } }` milik sub — dikompilasi statis
    /// (`props.name === "value"` → push classes), sama seperti variants komponen induk.
    variants: HashMap<String, HashMap<String, String>>,
    /// `defaultVariants` milik sub (hanya nilai string, sama seperti komponen induk).
    default_variants: HashMap<String, String>,
    /// `compoundVariants` milik sub — dikompilasi statis, semantik sama dengan
    /// `resolveCompound` di createComponent.ts.
    compound: Vec<CompoundRule>,
    /// `true` jika sub memakai fitur yang TIDAK dikompilasi statis di sini
    /// (`sizes`, `states`). Me-rewrite komponen seperti ini akan membuang fitur itu
    /// diam-diam, jadi komponen induknya dilewati dan diserahkan ke runtime JS
    /// (`createComponent`), yang menanganinya penuh.
    needs_runtime: bool,
    /// Class dari `sizes`/`states` milik sub — hanya untuk safelist (`all_classes`),
    /// tidak dipakai saat emit.
    extra_classes: Vec<String>,
}

/// Satu aturan `compoundVariants`: `{ tone: "a", disabled: true, class: "..." }`.
struct CompoundRule {
    /// (nama prop, literal JS). Dicocokkan sebagai `props[nama] === literal`, sama
    /// dengan `resolveCompound` di createComponent.ts: hanya props yang dilihat
    /// (bukan `defaultVariants`), dan SEMUA kondisi harus cocok.
    conditions: Vec<(String, String)>,
    class: String,
}

/// Fitur object-config sub yang tidak bisa dikompilasi statis (lihat `SubEntry`).
static RE_SUB_RUNTIME_FEATURE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\b(?:sizes|states)\s*:").unwrap()
});

/// Kumpulkan class dari `sizes`/`states` sebuah entri sub, untuk safelist.
fn collect_sub_extra_classes(inner: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for key in ["sizes", "states"] {
        if let Some(sec) = find_obj_section(inner, key) {
            for cls in parse_flat_string_map(sec).values() {
                out.extend(normalise_classes(cls));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Isi `[ ... ]` mulai dari `inner_start` (indeks tepat setelah `[`). Melewati isi
/// string ("…", '…', `…`) supaya `[`/`]` di dalam class arbitrary (`bg-[#fff]`) tidak
/// merusak hitungan kedalaman.
fn extract_bracket_inner(content: &str, inner_start: usize) -> Option<&str> {
    let s = &content[inner_start..];
    let b = s.as_bytes();
    let mut depth = 1i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' | b'\'' | b'`' => quote = Some(c),
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[..i]);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Inner content `[ ... ]` dari `key: [ ... ]` di dalam object literal.
fn find_array_section<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let search = format!("{}:", key);
    let key_pos = content.find(&search)?;
    let after = &content[key_pos + search.len()..];
    let trimmed = after.trim_start();
    if !trimmed.starts_with('[') {
        return None;
    }
    let ws_len = after.len() - trimmed.len();
    extract_bracket_inner(content, key_pos + search.len() + ws_len + 1)
}

/// Isi (tanpa kurung kurawal luar) setiap object `{ ... }` tingkat-atas di dalam sebuah array.
fn split_top_level_objects(content: &str) -> Vec<&str> {
    let b = content.as_bytes();
    let mut out: Vec<&str> = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' | b'\'' | b'`' => quote = Some(c),
            b'{' => {
                if depth == 0 {
                    start = i + 1;
                }
                depth += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    out.push(&content[start..i]);
                } else if depth < 0 {
                    depth = 0;
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

static RE_COMPOUND_CLASS_ENTRY: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"\bclass\s*:\s*(?:`([^`]*)`|"([^"]*)"|'([^']*)')"#).unwrap()
});
static RE_COMPOUND_COND: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(\w[\w-]*)\s*:\s*(?:"([^"]*)"|'([^']*)'|`([^`]*)`|(true|false)\b|(-?\d+(?:\.\d+)?)\b)"#)
        .unwrap()
});

/// Parse `compoundVariants: [{ tone: "a", disabled: true, class: \`...\` }, ...]`.
/// Aturan tanpa `class` dilewati (tidak punya efek). Kondisi string/boolean/angka
/// diemit sebagai literal JS agar `===` berperilaku sama dengan runtime.
fn parse_compound_variants(content: &str) -> Vec<CompoundRule> {
    let inner = match find_array_section(content, "compoundVariants") {
        Some(i) => i,
        None => return Vec::new(),
    };
    let mut rules: Vec<CompoundRule> = Vec::new();
    for obj in split_top_level_objects(inner) {
        let class_raw = match RE_COMPOUND_CLASS_ENTRY.captures(obj) {
            Some(c) => c
                .get(1)
                .or(c.get(2))
                .or(c.get(3))
                .map(|m| m.as_str().to_string())
                .unwrap_or_default(),
            None => continue,
        };
        let class = normalise_classes(&class_raw).join(" ");
        // Buang entri `class: ...` sebelum membaca kondisi, supaya isi class string
        // (mis. `data-[x]:bg-red`) tidak terbaca sebagai pasangan key: value.
        let rest = RE_COMPOUND_CLASS_ENTRY.replace(obj, "");
        let mut conditions: Vec<(String, String)> = Vec::new();
        for cap in RE_COMPOUND_COND.captures_iter(&rest) {
            let literal = if let Some(m) = cap.get(2).or(cap.get(3)).or(cap.get(4)) {
                serde_json_string(m.as_str())
            } else if let Some(m) = cap.get(5) {
                m.as_str().to_string()
            } else {
                cap[6].to_string()
            };
            conditions.push((cap[1].to_string(), literal));
        }
        rules.push(CompoundRule { conditions, class });
    }
    rules
}

/// Parse `defaultVariants: { tone: "primary", full: true, level: 2 }`. Semua nilai menjadi
/// string, sama dengan `String(v)` di runtime JS (`resolveVariants`).
///
/// `parse_flat_string_map` hanya mengenali nilai bertanda kutip, jadi default boolean/angka
/// (yang diizinkan tipe `defaultVariants`) terbuang diam-diam di jalur statis.
fn parse_default_variants(content: &str) -> HashMap<String, String> {
    let mut map: HashMap<String, String> = HashMap::new();
    for cap in RE_COMPOUND_COND.captures_iter(content) {
        let value = if let Some(m) = cap.get(2).or(cap.get(3)).or(cap.get(4)) {
            m.as_str().to_string()
        } else if let Some(m) = cap.get(5) {
            m.as_str().to_string()
        } else {
            cap[6].to_string()
        };
        map.insert(cap[1].to_string(), value);
    }
    map
}

/// Sisi kiri perbandingan sebuah variant: `props.x`, `(props.x ?? "d")`, atau
/// `String(props.x ?? "d")`.
///
/// Runtime JS men-string-kan props (`String(v)`) sebelum mencocokkan key variant, jadi
/// variant ber-key boolean/angka (`{ true: ..., false: ... }`, `{ 1: ..., 2: ... }`) harus
/// dibandingkan lewat `String()`; kalau tidak `full` bernilai `true` (boolean) tidak pernah
/// cocok dengan key "true". Variant ber-key teks biasa tetap `props.x === "v"`, yang
/// ekuivalen dengan runtime.
fn variant_lhs(name: &str, default: Option<&String>, values: &HashMap<String, String>) -> String {
    let core = match default {
        Some(d) => format!("props.{} ?? {}", name, serde_json_string(d)),
        None => format!("props.{}", name),
    };
    let stringify = values.keys().any(|k| {
        k == "true"
            || k == "false"
            || (!k.is_empty() && k.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-'))
    });
    if stringify {
        format!("String({})", core)
    } else if default.is_some() {
        format!("({})", core)
    } else {
        core
    }
}

/// Baris JS untuk `compoundVariants`: `if (props.a === "x" && ...) <var>.push("...");`.
fn compound_push_lines(rules: &[CompoundRule], indent: &str, var: &str) -> Vec<String> {
    rules
        .iter()
        .map(|r| {
            let push = format!("{}.push({});", var, serde_json_string(&r.class));
            if r.conditions.is_empty() {
                format!("{}{}", indent, push)
            } else {
                let cond = r
                    .conditions
                    .iter()
                    .map(|(k, v)| format!("props.{} === {}", k, v))
                    .collect::<Vec<_>>()
                    .join(" && ");
                format!("{}if ({}) {}", indent, cond, push)
            }
        })
        .collect()
}

/// Parse the `sub: { key: { tag: "...", base: \`...\` }, ... }` block.
fn parse_sub_map(content: &str) -> HashMap<String, SubEntry> {
    let mut result = HashMap::new();

    // Matches each sub entry in one of two forms:
    //   Shorthand: ("name" | "tag:name" | word)  :  ("cls" | `cls` | 'cls')
    //   Object:    ("name" | word)                :  {
    //
    // Groups: 1=dq-key  2=word-key  3=dq-value  4=bt-value  5=sq-value
    // No capture for `{` — object form detected when 3/4/5 are all absent.
    let re = Regex::new(
        r#"(?:"([^"\\]+)"|(\w[\w-]*))\s*:\s*(?:"([^"\\]*)"|`([^`]*)`|'([^']*)'|\{)"#,
    )
    .expect("parse_sub_map");

    let mut search_from = 0usize;
    loop {
        let slice = &content[search_from..];
        let cap = match re.captures(slice) {
            Some(c) => c,
            None => break,
        };

        let raw_key = cap
            .get(1)
            .or_else(|| cap.get(2))
            .map(|m| m.as_str())
            .unwrap_or("");

        // "div:action" → tag="div", sub_name="action"
        // "header"     → tag="header", sub_name="header"  (semantic HTML tag)
        // "icon"       → tag="span",   sub_name="icon"    (non-semantic → fallback span)
        let (tag, sub_name) = if let Some(pos) = raw_key.find(':') {
            let t = raw_key[..pos].to_string();
            let n = raw_key[pos + 1..].to_string();
            (if t.is_empty() { "span".to_string() } else { t }, n)
        } else {
            // Mirror JS SEMANTIC_HTML_TAGS check — bare keys that are NOT valid
            // HTML semantic tags fall back to "span", just like the JS runtime path.
            // Without this check, bare "body" → <body>, "title" → <title>, etc.
            const SEMANTIC_HTML_TAGS: &[&str] = &[
                "article", "aside", "details", "figcaption", "figure",
                "footer", "header", "main", "mark", "nav", "section", "summary", "time",
                "h1", "h2", "h3", "h4", "h5", "h6",
                "p", "ul", "ol", "li", "dl", "dt", "dd",
                "table", "thead", "tbody", "tfoot", "tr", "th", "td",
                "form", "fieldset", "legend", "label",
                "a", "button", "img", "span", "div",
                "blockquote", "pre", "code", "em", "strong", "small",
            ];
            let tag = if SEMANTIC_HTML_TAGS.contains(&raw_key) {
                raw_key.to_string()
            } else {
                "span".to_string()
            };
            (tag, raw_key.to_string())
        };

        let abs_end = search_from + cap.get(0).unwrap().end();

        if let Some(classes_raw) = cap.get(3).or_else(|| cap.get(4)).or_else(|| cap.get(5)) {
            // Shorthand string form
            let base = normalise_classes(classes_raw.as_str()).join(" ");
            result.insert(
                sub_name,
                SubEntry {
                    tag,
                    base,
                    variants: HashMap::new(),
                    default_variants: HashMap::new(),
                    compound: Vec::new(),
                    needs_runtime: false,
                    extra_classes: Vec::new(),
                },
            );
            search_from = abs_end;
        } else {
            // Object form — abs_end is right after the opening `{`
            match extract_brace_inner(content, abs_end) {
                Some(inner) => {
                    let inner_len = inner.len();
                    let obj_tag = extract_string_for_key(inner, "tag").unwrap_or(tag);
                    let base_raw = extract_string_for_key(inner, "base").unwrap_or_default();
                    let base = normalise_classes(&base_raw).join(" ");
                    let variants = find_obj_section(inner, "variants")
                        .map(parse_nested_string_map)
                        .unwrap_or_default();
                    let default_variants = find_obj_section(inner, "defaultVariants")
                        .map(parse_default_variants)
                        .unwrap_or_default();
                    let needs_runtime = RE_SUB_RUNTIME_FEATURE.is_match(inner);
                    let extra_classes = if needs_runtime {
                        collect_sub_extra_classes(inner)
                    } else {
                        Vec::new()
                    };
                    result.insert(
                        sub_name,
                        SubEntry {
                            tag: obj_tag,
                            base,
                            variants,
                            default_variants,
                            compound: parse_compound_variants(inner),
                            needs_runtime,
                            extra_classes,
                        },
                    );
                    search_from = abs_end + inner_len + 1;
                }
                None => break,
            }
        }
    }
    result
}


/// Emit a forwardRef component for `tw.tag({ base, variants, sizes, states, sub })`.
/// Variants: `props[variantName] === "value"` → apply classes.
/// Sizes:    `props.size === "sizeName"` → apply classes.
/// States:   `props[stateName]` (boolean) → apply classes.
/// Sub:      named child components attached via Object.assign (emits IIFE when non-empty).
fn render_object_config_component(
    tag: &str,
    fn_name: &str,
    comp_name: &str,
    base_classes: &str,
    variants: &HashMap<String, HashMap<String, String>>,
    default_variants: &HashMap<String, String>,
    sizes: &HashMap<String, String>,
    states: &HashMap<String, String>,
    compound: &[CompoundRule],
    sub: &HashMap<String, SubEntry>,
    dynamic_props: &[(String, String)],
) -> String {
    // ── Build the forwardRef body lines ──────────────────────────────────────
    let mut body: Vec<String> = Vec::new();
    body.push(format!(
        "React.forwardRef(function {fn_name}(props, ref) {{"
    ));
    body.push(format!(
        "  var _cls = [{}];",
        serde_json_string(base_classes)
    ));
    // Approach 3 (README §3.5): dynamic source props (`bg`, `headerColor`, ...)
    // get pulled into a CSS Variable `style`, merged with any caller `style`.
    if !dynamic_props.is_empty() {
        let dyn_line = dynamic_style_assign_line(dynamic_props);
        body.push(dyn_line.trim_end_matches('\n').to_string());
    }

    // Variant prop checks — inject ?? "defaultValue" if defaultVariants is set
    let mut variant_keys: Vec<String> = Vec::new();
    let mut sorted_variants: Vec<_> = variants.iter().collect();
    sorted_variants.sort_by_key(|(k, _)| k.as_str());
    for (variant_name, variant_values) in &sorted_variants {
        variant_keys.push(variant_name.to_string());
        let mut sorted_values: Vec<_> = variant_values.iter().collect();
        sorted_values.sort_by_key(|(k, _)| k.as_str());
        // Use nullish coalescing if this variant has a default; boolean/angka-keyed
        // variants dibandingkan lewat String() seperti runtime.
        let prop_expr = variant_lhs(variant_name, default_variants.get(*variant_name), variant_values);
        for (value, classes) in sorted_values {
            body.push(format!(
                "  if ({} === {}) _cls.push({});",
                prop_expr,
                serde_json_string(value),
                serde_json_string(classes),
            ));
        }
    }

    // Size prop checks — inject ?? "defaultSize" if present
    if !sizes.is_empty() {
        let default_size = default_variants.get("size");
        let size_expr = if let Some(default_val) = default_size {
            format!("(props.size ?? {})", serde_json_string(default_val))
        } else {
            "props.size".to_string()
        };
        let mut sorted_sizes: Vec<_> = sizes.iter().collect();
        sorted_sizes.sort_by_key(|(k, _)| k.as_str());
        for (size_name, classes) in sorted_sizes {
            body.push(format!(
                "  if ({} === {}) _cls.push({});",
                size_expr,
                serde_json_string(size_name),
                serde_json_string(classes),
            ));
        }
    }

    // compoundVariants — setelah variants/sizes, sebelum states (urutan sama dengan runtime)
    body.extend(compound_push_lines(compound, "  ", "_cls"));

    // Boolean state prop checks
    let mut state_keys: Vec<String> = Vec::new();
    let mut sorted_states: Vec<_> = states.iter().collect();
    sorted_states.sort_by_key(|(k, _)| k.as_str());
    for (state_name, classes) in sorted_states {
        state_keys.push(state_name.clone());
        body.push(format!(
            "  if (props.{}) _cls.push({});",
            state_name,
            serde_json_string(classes),
        ));
    }

    body.push("  if (props.className) _cls.push(props.className);".to_string());
    body.push("  var _p = Object.assign({}, props);".to_string());

    // Delete custom props so they don't reach the DOM element
    let mut deletes: Vec<String> = vec!["delete _p.className;".to_string()];
    for k in &variant_keys {
        deletes.push(format!("delete _p.{};", k));
    }
    if !sizes.is_empty() {
        deletes.push("delete _p.size;".to_string());
    }
    for k in &state_keys {
        deletes.push(format!("delete _p.{};", k));
    }
    let mut seen_dyn = std::collections::HashSet::new();
    for (source, _) in dynamic_props {
        if seen_dyn.insert(source.clone()) {
            deletes.push(format!("delete _p.{};", source));
        }
    }
    body.push(format!("  {}", deletes.join(" ")));

    let style_field = if dynamic_props.is_empty() {
        String::new()
    } else {
        ", style: _st".to_string()
    };
    body.push(format!(
        "  return React.createElement(\"{tag}\", Object.assign({{ref: ref}}, _p, {{className: _cls.filter(Boolean).join(\" \"){style_field}}}));",
        tag = tag,
    ));
    body.push("})".to_string());

    // ── If no sub-components, return the forwardRef directly ─────────────────
    if sub.is_empty() {
        return body.join("\n");
    }

    // ── Wrap in IIFE, attach sub-components via Object.assign ─────────────────
    // (function() {
    //   var _c = React.forwardRef(...);
    //   _c.header = React.forwardRef(function _Tw_Card_header(props, ref) { ... });
    //   return _c;
    // })()
    let mut iife: Vec<String> = Vec::new();
    iife.push("(function() {".to_string());
    iife.push(format!("  var _c = {};", body.join("\n  ")));

    let mut sorted_sub: Vec<_> = sub.iter().collect();
    sorted_sub.sort_by_key(|(k, _)| k.as_str());
    for (sub_name, entry) in sorted_sub {
        let sub_fn = format!("_Tw_{}_{}", comp_name, sub_name);
        let mut sb: Vec<String> = Vec::new();
        sb.push(format!(
            "  _c.{sub_name} = React.forwardRef(function {sub_fn}(props, ref) {{",
            sub_name = sub_name,
            sub_fn = sub_fn,
        ));
        sb.push(format!("    var _sc = [{}];", serde_json_string(&entry.base)));

        // Variants sub — pola sama dengan komponen induk, termasuk `?? default`.
        let mut sub_variant_keys: Vec<String> = Vec::new();
        let mut sorted_sub_variants: Vec<_> = entry.variants.iter().collect();
        sorted_sub_variants.sort_by_key(|(k, _)| k.as_str());
        for (variant_name, variant_values) in &sorted_sub_variants {
            sub_variant_keys.push(variant_name.to_string());
            let prop_expr =
                variant_lhs(variant_name, entry.default_variants.get(*variant_name), variant_values);
            let mut sorted_values: Vec<_> = variant_values.iter().collect();
            sorted_values.sort_by_key(|(k, _)| k.as_str());
            for (value, classes) in sorted_values {
                sb.push(format!(
                    "    if ({} === {}) _sc.push({});",
                    prop_expr,
                    serde_json_string(value),
                    serde_json_string(classes),
                ));
            }
        }

        sb.extend(compound_push_lines(&entry.compound, "    ", "_sc"));
        sb.push("    if (props.className) _sc.push(props.className);".to_string());
        // Props variant tidak boleh sampai ke elemen DOM.
        let mut sub_deletes = String::from("delete _sp.className;");
        for k in &sub_variant_keys {
            sub_deletes.push_str(&format!(" delete _sp.{};", k));
        }
        sb.push(format!("    var _sp = Object.assign({{}}, props); {}", sub_deletes));
        sb.push(format!(
            "    return React.createElement(\"{tag}\", Object.assign({{ref: ref}}, _sp, {{className: _sc.filter(Boolean).join(\" \")}}));",
            tag = entry.tag,
        ));
        sb.push("  });".to_string());
        iife.push(sb.join("\n"));
    }

    iife.push("  return _c;".to_string());
    iife.push("})()" .to_string());
    iife.join("\n")
}


// ─ OPTIMIZATION (Phase 1.3): Pre-compute component name index for O(1) lookups
// Replaces O(n×m) RE_COMP_NAME.captures_iter().find() pattern with HashMap
fn build_component_name_index(source: &str) -> HashMap<String, usize> {
    let mut index = HashMap::new();
    for cap in RE_COMP_NAME.captures_iter(source) {
        let pos = cap.get(0).map(|m| m.start()).unwrap_or(0);
        let name = cap[1].to_string();
        index.insert(name, pos);
    }
    index
}

// ─ OPTIMIZATION (Phase 3): Hybrid strategy for choosing AST vs Regex
// ─────────────────────────────────────────────────────────────────────────────
// Decides whether to use AST-based or regex-based template extraction
// based on file characteristics
fn should_use_ast_for_templates(source: &str) -> bool {
    // Use AST when:
    // 1. File is large enough to amortize parsing cost (>5KB)
    // 2. Multiple tw templates detected (>3) - TW patterns repeated
    // 3. File contains complex nesting patterns
    let template_count = source.matches("tw.").count();
    let file_size = source.len();

    // Heuristics: AST beneficial when template count * average_size > parsing_overhead
    (file_size > 5000 && template_count > 3) || (file_size > 10000 && template_count > 1)
}

// ─────────────────────────────────────────────────────────────────────────────
// Subcomponent block parser

pub(crate) const TRANSFORM_MARKER: &str = "/* @tw-transformed */";

pub fn parse_classes(input: String) -> Vec<ParsedClass> {
    parse_classes_inner(&input)
}

#[napi]
pub fn has_tw_usage(source: String) -> Option<bool> {
    let has = source.contains("tw.")
        || source.contains("from \"tailwind-styled-v4\"")
        || source.contains("from 'tailwind-styled-v4'");
    Some(has)
}

#[napi]
pub fn is_already_transformed(source: String) -> Option<bool> {
    Some(source.contains(TRANSFORM_MARKER))
}

#[napi]
pub fn analyze_rsc(source: String, _filename: String) -> RscAnalysis {
    // OPTIMIZATION: pre-allocate for typical hook/event count (max ~20 patterns)
    let mut patterns: Vec<String> = Vec::with_capacity(10);
    let mut reasons: Vec<String> = Vec::with_capacity(8);
    let mut confidence: u32 = 50; // default: heuristic

    // Explicit directives (confidence 100)
    let has_use_client = source.contains("\"use client\"") || source.contains("'use client'");
    let has_use_server = source.contains("\"use server\"") || source.contains("'use server'");

    if has_use_client {
        patterns.push("explicit:use-client".to_string());
        confidence = 100;
    }
    if has_use_server {
        patterns.push("explicit:use-server".to_string());
        confidence = 100;
    }

    let is_server = !has_use_client;

    if is_server {
        // React hooks detection
        let hooks = [
            ("useState", "hooks:useState"),
            ("useEffect", "hooks:useEffect"),
            ("useRef", "hooks:useRef"),
            ("useCallback", "hooks:useCallback"),
            ("useMemo", "hooks:useMemo"),
            ("useContext", "hooks:useContext"),
            ("useReducer", "hooks:useReducer"),
            ("useLayoutEffect", "hooks:useLayoutEffect"),
            ("useTransition", "hooks:useTransition"),
            ("useId", "hooks:useId"),
        ];
        for (hook, pat) in &hooks {
            if source.contains(hook) {
                patterns.push(pat.to_string());
                reasons.push(format!("uses React hook: {}", hook));
                confidence = confidence.max(90);
            }
        }

        // Event handler props
        let events = [
            ("onClick", "event:onClick"),
            ("onChange", "event:onChange"),
            ("onSubmit", "event:onSubmit"),
            ("onKeyDown", "event:onKeyDown"),
            ("onKeyUp", "event:onKeyUp"),
            ("onMouseEnter", "event:onMouseEnter"),
            ("onFocus", "event:onFocus"),
            ("onBlur", "event:onBlur"),
            ("onInput", "event:onInput"),
            ("onScroll", "event:onScroll"),
            ("onTouchStart", "event:onTouchStart"),
            ("onPointerDown", "event:onPointerDown"),
        ];
        for (ev, pat) in &events {
            if source.contains(ev) {
                patterns.push(pat.to_string());
                reasons.push(format!("uses event handler: {}", ev));
                confidence = confidence.max(85);
            }
        }

        // Browser APIs
        let browser_apis = [
            ("window.", "browser:window"),
            ("document.", "browser:document"),
            ("localStorage", "browser:localStorage"),
            ("sessionStorage", "browser:sessionStorage"),
            ("navigator.", "browser:navigator"),
            ("location.", "browser:location"),
            ("history.", "browser:history"),
        ];
        for (api, pat) in &browser_apis {
            if source.contains(api) {
                patterns.push(pat.to_string());
                reasons.push(format!("uses browser API: {}", api.trim_end_matches('.')));
                confidence = confidence.max(80);
            }
        }

        // Dynamic imports with client-only packages
        if source.contains("import(") {
            patterns.push("dynamic-import".to_string());
        }

        // Interactive Tailwind variants — CSS only, NOT a reason for "use client"
        // hover:, focus:, active:, dll dikompilasi ke CSS class, tidak butuh client JS
        if RE_INTERACTIVE.is_match(&source) {
            patterns.push("tw:interactive-variants".to_string());
            // Sengaja TIDAK ditambahkan ke reasons — tidak perlu client boundary
        }
    }

    let needs_client = is_server && !reasons.is_empty();

    RscAnalysis {
        is_server,
        needs_client_directive: needs_client,
        client_reasons: reasons,
        detected_patterns: patterns,
        confidence,
    }
}

#[napi]
pub fn transform_source(source: String, opts: Option<HashMap<String, String>>) -> TransformResult {
    // Guard: already transformed
    if source.contains(TRANSFORM_MARKER) {
        return TransformResult {
            code: source,
            classes: vec![],
            changed: false,
            rsc_json: None,
            metadata_json: None,
            dynamic_css_json: None,
        };
    }

    let _opts = opts.unwrap_or_default();
    let mut code = source.clone();
    // ─ OPTIMIZATION (Phase 1.1): Pre-allocate main vectors for transform_source
    let mut all_classes: Vec<String> = Vec::with_capacity(32);
    let mut changed = false;
    let mut needs_react = false;
    // OPTIMIZATION: pre-allocate metadata (max 1 per component found)
    let mut all_metadata: Vec<String> = Vec::with_capacity(8);
    // Mode 2: generated `.tw-Comp-prop { prop: var(--Comp-prop, fallback); }` rules
    let mut dynamic_css: Vec<String> = Vec::new();

    // ─ OPTIMIZATION (Phase 1.3): Build component name index once, O(1) lookups in loop
    let comp_name_index = build_component_name_index(&source);

    // STEP 1: tw.tag`classes`  —  Hybrid AST/regex extraction
    {
        let snap = code.clone();
        // OPTIMIZATION: pre-allocate replacements (typical: 1-5 tw components per file)
        let mut replacements: Vec<(String, String)> = Vec::with_capacity(4);

        // ─ OPTIMIZATION (Phase 3): Hybrid AST/regex routing
        if should_use_ast_for_templates(&source) {
            // AST path: parse once, extract structurally
            let (ast_templates, _, had_error) = ast_optimizer::extract_templates_from_ast(&snap);
            if !had_error {
                for tmpl in ast_templates {
                    let comp_name = comp_name_index
                        .iter()
                        .filter(|(_, &pos)| pos < tmpl.position)
                        .max_by_key(|(_, &pos)| pos)
                        .map(|(name, _)| name.clone())
                        .unwrap_or_else(|| format!("Tw_{}", tmpl.tag));

                    // Mode 2: rewrite `${...}` tokens in the raw content BEFORE
                    // splitting into base/sub-component blocks, so both paths see
                    // plain static class names (their own scoped `tw-Comp-prop`
                    // class) instead of unresolved template placeholders.
                    let mut comp_dyn_props: Vec<(String, String)> = Vec::new();
                    let resolved_content = resolve_dynamic_classes(
                        &tmpl.content,
                        &comp_name,
                        None,
                        &mut dynamic_css,
                        &mut comp_dyn_props,
                    );

                    if has_unparseable_dynamic_expressions(&tmpl.content, &resolved_content) {
                        continue;
                    }

                    let (base_content, sub_comps) =
                        parse_subcomponent_blocks(&resolved_content, &comp_name);
                    let base_classes_vec = normalise_classes(&base_content);
                    let base_classes = base_classes_vec.join(" ");

                    all_classes.extend(base_classes_vec.clone());
                    for sub in &sub_comps {
                        all_classes.extend(normalise_classes(&sub.classes));
                    }

                    // Reconstruct the full match: tw.tag`content`
                    let full_match = format!("tw.{}`{}`", tmpl.tag, tmpl.content);

                    // Guard: skip static replacement kalau ada .extend/.withVariants/
                    // .animate langsung nempel di backtick penutup — method2 ini butuh
                    // full createComponent runtime, forwardRef polos gak punya mereka.
                    // .withSub<>() TIDAK di-skip — runtime-nya no-op (() => component),
                    // jadi aman di-static-replace + emit withSub() call di output.
                    let match_end = snap[tmpl.position..]
                        .find(&full_match)
                        .map(|off| tmpl.position + off + full_match.len())
                        .unwrap_or(tmpl.position + full_match.len());
                    if must_skip_chain(&snap, match_end) {
                        continue;
                    }
                    let with_sub = has_with_sub_chain(&snap, match_end);

                    let hash = short_hash(&format!("{}_{}", comp_name, base_classes));
                    let base_scoped = format!("{}_{}", comp_name, hash);
                    let meta = build_metadata_json(&comp_name, &tmpl.tag, &base_scoped, &sub_comps);
                    all_metadata.push(meta);

                    let fn_name = format!("_Tw_{}", comp_name);
                    let replacement = if sub_comps.is_empty() {
                        render_static_component(&tmpl.tag, &base_classes, &fn_name, with_sub, &comp_dyn_props)
                    } else {
                        render_compound_component(
                            &tmpl.tag,
                            &base_classes,
                            &fn_name,
                            &sub_comps,
                            &comp_name,
                            with_sub,
                            &comp_dyn_props,
                        )
                    };

                    replacements.push((full_match, replacement));
                }
                if !replacements.is_empty() {
                    changed = true;
                    needs_react = true;
                }
            }
        }

        // Regex fallback (or primary path for small files / AST errors)
        if replacements.is_empty() {
            for cap in RE_TEMPLATE.captures_iter(&snap) {
                let mat = cap.get(0).unwrap();
                let full_match = mat.as_str().to_string();
                let match_end = mat.end();
                let tag = cap[2].to_string();
                let content = cap[3].to_string();

                // ─ OPTIMIZATION (Phase 1.3): Use pre-built index instead of O(n×m) regex scan
                // Find nearest component name before this template by looking in index
                let comp_name = {
                    let template_pos = snap.find(&full_match).unwrap_or(0);
                    comp_name_index
                        .iter()
                        .filter(|(_, &pos)| pos < template_pos)
                        .max_by_key(|(_, &pos)| pos)
                        .map(|(name, _)| name.clone())
                        .unwrap_or_else(|| format!("Tw_{}", tag))
                };

                // Mode 2: resolve `${...}` tokens into scoped CSS Variable classes
                // instead of skipping the whole component (see AST path above).
                let mut comp_dyn_props: Vec<(String, String)> = Vec::new();
                let resolved_content = resolve_dynamic_classes(
                    &content,
                    &comp_name,
                    None,
                    &mut dynamic_css,
                    &mut comp_dyn_props,
                );

                if has_unparseable_dynamic_expressions(&content, &resolved_content) {
                    continue;
                }

                let (base_content, sub_comps) = parse_subcomponent_blocks(&resolved_content, &comp_name);

                let base_classes_vec = normalise_classes(&base_content);
                let base_classes = base_classes_vec.join(" ");

                all_classes.extend(base_classes_vec.clone());
                for sub in &sub_comps {
                    all_classes.extend(normalise_classes(&sub.classes));
                }

                // Guard: skip hanya untuk .extend/.withVariants/.animate — butuh full
                // createComponent runtime. .withSub<>() tetap di-static-replace karena
                // runtime-nya no-op (() => component); compiler emit withSub() call di
                // output dan attach method ke forwardRef result via render helper.
                if must_skip_chain(&snap, match_end) {
                    continue;
                }
                let with_sub = has_with_sub_chain(&snap, match_end);

                let hash = short_hash(&format!("{}_{}", comp_name, base_classes));
                let base_scoped = format!("{}_{}", comp_name, hash);

                let meta = build_metadata_json(&comp_name, &tag, &base_scoped, &sub_comps);
                all_metadata.push(meta);

                let fn_name = format!("_Tw_{}", comp_name);
                let replacement = if sub_comps.is_empty() {
                    render_static_component(&tag, &base_classes, &fn_name, with_sub, &comp_dyn_props)
                } else {
                    render_compound_component(
                        &tag,
                        &base_classes,
                        &fn_name,
                        &sub_comps,
                        &comp_name,
                        with_sub,
                        &comp_dyn_props,
                    )
                };

                replacements.push((full_match, replacement));
                changed = true;
                needs_react = true;
            }
        }

        for (from, to) in replacements {
            code = code.replacen(&from, &to, 1);
        }
    }

    // STEP 2: tw(Component)`classes`
    {
        let snap = code.clone();
        let mut replacements: Vec<(String, String)> = Vec::new();

        for cap in RE_WRAP.captures_iter(&snap) {
            let full_match = cap[0].to_string();
            let wrapped_comp = cap[1].to_string();
            let content = cap[2].to_string();

            // Mode 2: resolve `${...}` tokens instead of skipping the wrapper.
            let mut comp_dyn_props: Vec<(String, String)> = Vec::new();
            let resolved_content = resolve_dynamic_classes(
                &content,
                &wrapped_comp,
                None,
                &mut dynamic_css,
                &mut comp_dyn_props,
            );

            if has_unparseable_dynamic_expressions(&content, &resolved_content) {
                continue;
            }

            let extra = normalise_classes(&resolved_content).join(" ");
            all_classes.extend(extra.split_whitespace().map(String::from));
            changed = true;
            needs_react = true;

            let fn_name = format!("_TwWrap_{}", wrapped_comp);
            let replacement = if comp_dyn_props.is_empty() {
                format!(
                    "React.forwardRef(function {fn_name}(props, ref) {{\n  var _c = [{extra_json}, props.className].filter(Boolean).join(\" \");\n  return React.createElement({wrapped}, Object.assign({{}}, props, {{ ref, className: _c }}));\n}})",
                    fn_name = fn_name,
                    extra_json = serde_json_string(&extra),
                    wrapped = wrapped_comp,
                )
            } else {
                // Approach 3 (see README §3.5): dynamic source props are pulled out
                // into a CSS Variable `style`, merged with any caller-provided
                // `style`, and not forwarded to the wrapped component as-is.
                let dyn_style_line = dynamic_style_assign_line(&comp_dyn_props);
                let delete_dyn_props = delete_dynamic_props_line(&comp_dyn_props);
                format!(
                    "React.forwardRef(function {fn_name}(props, ref) {{\n  var _c = [{extra_json}, props.className].filter(Boolean).join(\" \");\n{dyn_style_line}  var _r = Object.assign({{}}, props);\n  delete _r.className;{delete_dyn_props}\n  return React.createElement({wrapped}, Object.assign({{}}, _r, {{ ref, className: _c, style: _st }}));\n}})",
                    fn_name = fn_name,
                    extra_json = serde_json_string(&extra),
                    wrapped = wrapped_comp,
                )
            };

            replacements.push((full_match, replacement));
        }

        for (from, to) in replacements {
            code = code.replacen(&from, &to, 1);
        }
    }

    // STEP 3: tw.tag({ base, variants, sizes, states }) — object config syntax
    //
    // Unlike STEP 1/2 (template literals), this syntax passes a plain JS object.
    // The Rust transformer parses the object fields at build time and emits a
    // static forwardRef component — no `tw` or native binding needed at runtime.
    //
    // Condition: only process if the inner paren starts with `{` (object literal).
    // Plain function calls like `tw(Component)` are already handled by STEP 2.
    {
        let snap = code.clone();

        // Build component name index for object config declarations:
        //   const Button = tw.button({ ... })  →  "Button"
        let obj_comp_index: HashMap<String, usize> = {
            let mut idx = HashMap::new();
            for cap in RE_OBJ_COMP_NAME.captures_iter(&snap) {
                let pos = cap.get(0).map(|m| m.start()).unwrap_or(0);
                idx.insert(cap[1].to_string(), pos);
            }
            idx
        };

        let mut replacements: Vec<(String, String)> = Vec::with_capacity(4);
        let mut search_from = 0usize;

        loop {
            let slice = &snap[search_from..];
            let cap = match RE_OBJ_CONFIG_START.captures(slice) {
                Some(c) => c,
                None => break,
            };

            let tag = cap[1].to_string();
            let rel_start = cap.get(0).unwrap().start();
            let rel_end = cap.get(0).unwrap().end(); // position right after `(`

            let abs_match_start = search_from + rel_start;
            let abs_paren_pos = search_from + rel_end - 1; // the `(`

            let paren_end = match find_matching_paren_from(&snap, abs_paren_pos) {
                Some(p) => p,
                None => {
                    search_from += rel_end;
                    continue;
                }
            };

            // Inner content between the parens
            let inner_paren = &snap[abs_paren_pos + 1..paren_end];
            let inner_trimmed = inner_paren.trim_start();

            // Guard: must be an object literal `{...}`, not a wrapped component
            if !inner_trimmed.starts_with('{') {
                search_from = paren_end + 1;
                continue;
            }

            // Extract the inner object content (skip outer `{`)
            let obj_content = match extract_brace_inner(inner_trimmed, 1) {
                Some(c) => c.to_string(),
                None => {
                    search_from = paren_end + 1;
                    continue;
                }
            };

            // Resolve component name from declaration (moved earlier — needed
            // for CSS Variable naming in the Mode 2 dynamic-token resolution below).
            let comp_name = obj_comp_index
                .iter()
                .filter(|(_, &pos)| pos < abs_match_start)
                .max_by_key(|(_, &pos)| pos)
                .map(|(name, _)| name.clone())
                .unwrap_or_else(|| format!("Tw_{}", tag));

            // Field tingkat-atas komponen induk dibaca dari config TANPA blok `sub`.
            // Pencarian `base:` / `variants:` / dst. menyisir seluruh teks, jadi tanpa
            // ini `variants:` milik sub terbaca sebagai variants induk (dan `base:` sub
            // bisa terbaca sebagai base induk bila `sub` ditulis lebih dulu).
            let top_content = remove_obj_section(&obj_content, "sub");

            // Parse fields
            let mut comp_dyn_props: Vec<(String, String)> = Vec::new();
            let base_raw = extract_string_for_key(&top_content, "base").unwrap_or_default();
            let base_classes = resolve_dynamic_classes(
                &normalise_classes(&base_raw).join(" "),
                &comp_name,
                None,
                &mut dynamic_css,
                &mut comp_dyn_props,
            );

            let mut variants = find_obj_section(&top_content, "variants")
                .map(parse_nested_string_map)
                .unwrap_or_default();
            for (variant_key, opts) in variants.iter_mut() {
                for (opt_key, cls) in opts.iter_mut() {
                    let scope = format!("{}-{}", variant_key, opt_key);
                    *cls = resolve_dynamic_classes(
                        cls,
                        &comp_name,
                        Some(&scope),
                        &mut dynamic_css,
                        &mut comp_dyn_props,
                    );
                }
            }

            let default_variants = find_obj_section(&top_content, "defaultVariants")
                .map(parse_default_variants)
                .unwrap_or_default();

            let mut sizes = find_obj_section(&top_content, "sizes")
                .map(parse_flat_string_map)
                .unwrap_or_default();
            for (k, v) in sizes.iter_mut() {
                *v = resolve_dynamic_classes(v, &comp_name, Some(k), &mut dynamic_css, &mut comp_dyn_props);
            }

            let mut states = find_obj_section(&top_content, "states")
                .map(parse_flat_string_map)
                .unwrap_or_default();
            for (k, v) in states.iter_mut() {
                *v = resolve_dynamic_classes(v, &comp_name, Some(k), &mut dynamic_css, &mut comp_dyn_props);
            }

            let mut compound = parse_compound_variants(&top_content);
            for (i, rule) in compound.iter_mut().enumerate() {
                let scope = format!("compound-{}", i);
                rule.class = resolve_dynamic_classes(
                    &rule.class,
                    &comp_name,
                    Some(&scope),
                    &mut dynamic_css,
                    &mut comp_dyn_props,
                );
            }

            let mut sub = find_obj_section(&obj_content, "sub")
                .map(|s| parse_sub_map(s))
                .unwrap_or_default();
            for (sub_name, entry) in sub.iter_mut() {
                entry.base = resolve_dynamic_classes(
                    &entry.base,
                    &comp_name,
                    Some(sub_name),
                    &mut dynamic_css,
                    &mut comp_dyn_props,
                );
                for (i, rule) in entry.compound.iter_mut().enumerate() {
                    let scope = format!("{}-compound-{}", sub_name, i);
                    rule.class = resolve_dynamic_classes(
                        &rule.class,
                        &comp_name,
                        Some(&scope),
                        &mut dynamic_css,
                        &mut comp_dyn_props,
                    );
                }
                for (variant_key, opts) in entry.variants.iter_mut() {
                    for (opt_key, cls) in opts.iter_mut() {
                        let scope = format!("{}-{}-{}", sub_name, variant_key, opt_key);
                        *cls = resolve_dynamic_classes(
                            cls,
                            &comp_name,
                            Some(&scope),
                            &mut dynamic_css,
                            &mut comp_dyn_props,
                        );
                    }
                }
            }

            // Dedup by source prop name (first occurrence wins) — if the same
            // `${x}` name is reused across base/variants/sub, it's one prop
            // driving potentially multiple CSS Variables. See README §3.5.
            {
                let mut seen = std::collections::HashSet::new();
                comp_dyn_props.retain(|(source, _)| seen.insert(source.clone()));
            }

            // Skip if the object is empty / not a TwConfig
            if base_classes.is_empty()
                && variants.is_empty()
                && compound.is_empty()
                && sizes.is_empty()
                && states.is_empty()
                && sub.is_empty()
            {
                search_from = paren_end + 1;
                continue;
            }

            // Collect all Tailwind classes for content scanning
            all_classes.extend(normalise_classes(&base_classes));
            for inner_map in variants.values() {
                for cls in inner_map.values() {
                    all_classes.extend(normalise_classes(cls));
                }
            }
            for rule in &compound {
                all_classes.extend(normalise_classes(&rule.class));
            }
            for cls in sizes.values() {
                all_classes.extend(normalise_classes(cls));
            }
            for cls in states.values() {
                all_classes.extend(normalise_classes(cls));
            }
            for entry in sub.values() {
                all_classes.extend(normalise_classes(&entry.base));
                for opts in entry.variants.values() {
                    for cls in opts.values() {
                        all_classes.extend(normalise_classes(cls));
                    }
                }
                for rule in &entry.compound {
                    all_classes.extend(normalise_classes(&rule.class));
                }
                all_classes.extend(entry.extra_classes.iter().cloned());
            }

            // Pengaman: lewati penggantian statis jika binding ini nantinya dirangkai (chained)
            // melalui API runtime (.extend / .withVariants / .animate / .withSub).
            // forwardRef statis yang dihasilkan di bawah ini adalah komponen polos —
            // tidak memiliki metode-metode tersebut. Mengganti deklarasi di sini
            // akan secara diam-diam mengubah `Foo.extend(...)` menjadi TypeError runtime
            // ("Foo.extend is not a function") meskipun kode sumbernya tampak benar.
            // Kelas-kelas sudah dikumpulkan ke dalam all_classes di atas, sehingga
            // output safelist CSS tidak terpengaruh oleh dilewatinya penulisan ulang JS.
            // Menggunakan Regex (bukan `contains` biasa) agar pemformatan seperti
            // `Foo .extend(` atau `Foo\n  .extend(` tetap memicu pengaman ini,
            // bukan hanya bentuk tanpa spasi saja.
            let is_chained = Regex::new(&format!(
                r"\b{}\s*\.\s*(?:extend|withVariants|animate|withSub)\b",
                regex::escape(&comp_name)
            ))
            .map(|re| re.is_match(&snap))
            .unwrap_or(false);
            // Pengaman kedua: sub dengan sizes/states belum bisa dikompilasi statis di
            // sini (`variants`/`defaultVariants`/`compoundVariants` sub sudah, lewat
            // `render_object_config_component`). Jika di-rewrite, fitur itu terbuang
            // diam-diam. Lewati rewrite supaya runtime JS (`createComponent`) yang
            // menanganinya. Class-nya tetap dikumpulkan ke `all_classes` di atas, sama
            // seperti jalur `is_chained`; perlu dicatat bahwa `classes` hanya
            // dikembalikan bila file punya rewrite lain (`changed == true`), sesuai
            // early-return di bawah.
            let sub_needs_runtime = sub.values().any(|e| e.needs_runtime);

            // Pengaman ketiga: nilai yang tidak bisa dibaca sebagai literal.
            //  - non-literal (`base: fieldStyle`, `a + b`, spread, shorthand): bagian itu
            //    terbuang diam-diam jika di-rewrite, mis. `_cls = [""]`.
            //  - `${...}` yang tersisa setelah resolusi dynamic (mis. `${fieldStyle} bg-x`):
            //    akan masuk ke class sebagai teks mentah.
            // Dalam kedua kasus runtime JS yang mengevaluasi ekspresinya.
            let unresolved = |c: &str| c.contains("${");
            let unresolved_dynamic = unresolved(&base_classes)
                || variants.values().any(|m| m.values().any(|c| unresolved(c)))
                || sizes.values().any(|c| unresolved(c))
                || states.values().any(|c| unresolved(c))
                || compound.iter().any(|r| unresolved(&r.class))
                || sub.values().any(|e| {
                    unresolved(&e.base)
                        || e.variants.values().any(|m| m.values().any(|c| unresolved(c)))
                        || e.compound.iter().any(|r| unresolved(&r.class))
                });
            let has_non_literal = config_has_non_literal_values(&obj_content);

            if is_chained || sub_needs_runtime || has_non_literal || unresolved_dynamic {
                search_from = paren_end + 1;
                continue;
            }

            let fn_name = format!("_Tw_{}", comp_name);
            let full_match = snap[abs_match_start..=paren_end].to_string();
            let replacement = render_object_config_component(
                &tag,
                &fn_name,
                &comp_name,
                &base_classes,
                &variants,
                &default_variants,
                &sizes,
                &states,
                &compound,
                &sub,
                &comp_dyn_props,
            );

            replacements.push((full_match, replacement));
            changed = true;
            needs_react = true;

            search_from = paren_end + 1;
        }

        for (from, to) in replacements {
            code = code.replacen(&from, &to, 1);
        }
    }

    if !changed {
        return TransformResult {
            code: source,
            classes: vec![],
            changed: false,
            rsc_json: None,
            metadata_json: None,
            dynamic_css_json: None,
        };
    }
    if needs_react
        && !source.contains("import React")
        && !source.contains("import * as React")
    {
        code = format!("import React from \"react\";\n{}", code);
    }

    // STEP 4: Strip named imports from "zares-css" that are no longer
    // referenced anywhere in the transformed code.
    //
    // BUG (fixed here): the old logic only checked whether any `tw.xxx(`/
    // `tw.xxx\`` usage remained, and if not, deleted the *entire* import
    // line — including any OTHER still-used specifier on the same line
    // (`server`, `cn`, `t`, `cssVar`, ...). Anything not written as `tw.*`
    // — e.g. Avatar.tsx's `server.div({...})` (object-config, RSC-only) or
    // Card.tsx's bare `cn(className)` call — kept its call site in the code
    // while losing its import binding, producing
    // `ReferenceError: server is not defined` / `ReferenceError: cn is not defined`
    // at module evaluation.
    //
    // Fix: check each named specifier individually against the code with
    // the import line itself removed, and only drop the ones that truly
    // have no remaining reference. This also naturally subsumes the old
    // `tw`-specific check (a bare `\btw\b` match covers `tw.div(`, `tw.div\`` `,
    // and `tw(Component)\`` ` alike).
    if let Some(import_caps) = RE_IMPORT_LINE.captures(&code) {
        let full_import = import_caps.get(0).unwrap().as_str().to_string();
        let specifiers_raw = import_caps.get(1).unwrap().as_str().to_string();
        let code_minus_import = code.replacen(&full_import, "", 1);

        let all_specifiers: Vec<String> = specifiers_raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let kept_specifiers: Vec<String> = all_specifiers
            .iter()
            .filter(|spec| {
                // Handle potential `Foo as Bar` aliases — the binding actually
                // referenced in the file body is the local (right-hand) name.
                let local_name = spec.split_whitespace().last().map(|s| s.to_string()).unwrap_or_else(|| (*spec).clone());
                match Regex::new(&format!(r"\b{}\b", regex::escape(&local_name))) {
                    Ok(usage_re) => usage_re.is_match(&code_minus_import),
                    Err(_) => true, // never drop a specifier on a regex build failure
                }
            })
            .cloned()
            .collect();

        if kept_specifiers.is_empty() {
            code = code.replacen(&full_import, "", 1);
        } else if kept_specifiers.len() != all_specifiers.len() {
            let new_import = format!(
                "import {{ {} }} from \"tailwind-styled-v4\";\n",
                kept_specifiers.join(", ")
            );
            code = code.replacen(&full_import, &new_import, 1);
        }
        // else: every specifier is still referenced — leave the import line untouched.
    }

    // STEP 5: Inject transform marker
    code = format!("{}\n{}", TRANSFORM_MARKER, code);

    all_classes.sort();
    all_classes.dedup();

    let metadata_json = if all_metadata.is_empty() {
        None
    } else {
        Some(format!("[{}]", all_metadata.join(",")))
    };

    let rsc = analyze_rsc(source.clone(), String::new());
    let rsc_json = Some(format!(
        "{{\"isServer\":{},\"needsClientDirective\":{}}}",
        rsc.is_server, rsc.needs_client_directive
    ));

    let dynamic_css_json = if dynamic_css.is_empty() {
        None
    } else {
        Some(format!(
            "[{}]",
            dynamic_css
                .iter()
                .map(|s| serde_json_string(s))
                .collect::<Vec<_>>()
                .join(",")
        ))
    };

    TransformResult {
        code,
        classes: all_classes,
        changed: true,
        rsc_json,
        metadata_json,
        dynamic_css_json,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
#[cfg(test)]
mod mode2_probe_tests {
    use super::*;

    #[test]
    fn probe_dynamic_template_literal() {
        let src = r#"
const Card = tw.div`rounded-xl shadow-sm p-6 bg-[${color}]`;
"#;
        let result = transform_source(src.to_string(), None);
        println!("---- OUTPUT CODE ----\n{}", result.code);
        println!("---- CLASSES ----\n{:?}", result.classes);
        println!("---- CHANGED ----\n{:?}", result.changed);
        // Does output contain a CSS variable reference like var(--Card-...)?
        let has_css_var = result.code.contains("var(--") || result.classes.iter().any(|c| c.contains("var(--"));
        println!("---- HAS CSS VAR IN OUTPUT? {} ----", has_css_var);
    }

    #[test]
    fn probe_dynamic_object_config() {
        let src = r#"
const Button = tw.button({
  base: `px-4 py-2 rounded-lg font-medium bg-[${bg}] text-[${textColor}]`,
});
"#;
        let result = transform_source(src.to_string(), None);
        println!("---- OUTPUT CODE (object) ----\n{}", result.code);
        println!("---- CLASSES (object) ----\n{:?}", result.classes);
        let has_css_var = result.code.contains("var(--");
        println!("---- HAS CSS VAR IN OBJECT OUTPUT? {} ----", has_css_var);
    }

    // ── sub-component object config: tag resolution + variants ────────────────

    #[test]
    fn parse_sub_map_resolves_tag_like_js_runtime() {
        let content = r#"
            "span:status": { base: `mt-4 rounded-full`, variants: { status: { menunggu: `bg-amber-100` } }, defaultVariants: { status: "menunggu" } },
            canvas: { base: `p-6` },
            header: { base: `px-4` },
            box: { tag: "div", base: `p-2` },
            "h2:title": `text-xl`,
        "#;
        let map = parse_sub_map(content);

        // prefix "tag:name" → name tanpa prefix, tag dari prefix
        let status = map.get("status").expect("status registered by name, not raw key");
        assert_eq!(status.tag, "span");
        assert!(!map.contains_key("span:status"));
        // variants + defaultVariants sub dikompilasi statis (tidak perlu runtime JS)
        assert!(!status.needs_runtime);
        assert_eq!(status.variants["status"]["menunggu"], "bg-amber-100");
        assert_eq!(status.default_variants["status"], "menunggu");

        // key polos non-semantik → span (sama dengan runtime JS dan types.ts)
        assert_eq!(map.get("canvas").unwrap().tag, "span");
        // key polos semantik → tag itu sendiri
        assert_eq!(map.get("header").unwrap().tag, "header");
        // field `tag` eksplisit menang
        assert_eq!(map.get("box").unwrap().tag, "div");
        // string shorthand tetap
        assert_eq!(map.get("title").unwrap().tag, "h2");
        assert!(!map.get("title").unwrap().needs_runtime);
        assert!(!map.get("canvas").unwrap().needs_runtime);
    }

    #[test]
    fn parse_sub_map_flags_features_that_need_runtime() {
        let content = r#"
            "span:b": { base: `x`, sizes: { sm: `text-sm` } },
            "span:c": { base: `x`, states: { active: `ring-2` } },
            "span:d": { base: `x`, compoundVariants: [{ tone: "x", class: `bg-red-500` }] },
        "#;
        let map = parse_sub_map(content);
        for name in ["b", "c"] {
            assert!(map.get(name).unwrap().needs_runtime, "{} harus needs_runtime", name);
        }
        assert!(map.get("b").unwrap().extra_classes.iter().any(|c| c == "text-sm"));
        assert!(map.get("c").unwrap().extra_classes.iter().any(|c| c == "ring-2"));
        // compoundVariants sub dikompilasi statis, tidak perlu runtime JS
        let d = map.get("d").unwrap();
        assert!(!d.needs_runtime);
        assert_eq!(d.compound.len(), 1);
        assert_eq!(d.compound[0].class, "bg-red-500");
    }

    #[test]
    fn parse_compound_variants_handles_literals_and_tricky_class_strings() {
        let content = r#"
            base: `x`,
            compoundVariants: [
              { tone: "primary", size: 'lg', class: `bg-[#fff] data-[state=open]:ring-2` },
              { disabled: true, count: 3, class: "opacity-50" },
              { class: `always-on` },
              { tone: "primary" },
            ],
            defaultVariants: { tone: "primary" },
        "#;
        let rules = parse_compound_variants(content);
        // aturan tanpa `class` dilewati
        assert_eq!(rules.len(), 3);

        assert_eq!(
            rules[0].conditions,
            vec![("tone".to_string(), "\"primary\"".to_string()), ("size".to_string(), "\"lg\"".to_string())]
        );
        // `[`/`]` dan `key:value` di dalam class string tidak merusak parsing
        assert!(rules[0].class.contains("bg-[#fff]"), "{}", rules[0].class);
        assert!(rules[0].class.contains("data-[state=open]:ring-2"), "{}", rules[0].class);

        assert_eq!(
            rules[1].conditions,
            vec![("disabled".to_string(), "true".to_string()), ("count".to_string(), "3".to_string())]
        );
        assert!(rules[2].conditions.is_empty());

        let lines = compound_push_lines(&rules, "  ", "_cls");
        assert_eq!(lines[1], r#"  if (props.disabled === true && props.count === 3) _cls.push("opacity-50");"#);
        assert_eq!(lines[2], r#"  _cls.push("always-on");"#);
        // tanpa compoundVariants → kosong
        assert!(parse_compound_variants("base: `x`").is_empty());
    }

    #[test]
    fn parent_compound_variants_are_compiled_statically() {
        let src = r#"
const Button = tw.button({
  base: `px-4`,
  variants: { tone: { primary: `bg-blue-600`, ghost: `bg-transparent` }, size: { sm: `text-sm`, lg: `text-lg` } },
  compoundVariants: [{ tone: "primary", size: "lg", class: `shadow-lg` }],
});
"#;
        let result = transform_source(src.to_string(), None);
        assert!(result.changed, "{}", result.code);
        assert!(
            result.code.contains(r#"if (props.tone === "primary" && props.size === "lg") _cls.push("shadow-lg");"#),
            "compoundVariants induk harus di-emit:\n{}",
            result.code
        );
        assert!(result.classes.iter().any(|c| c == "shadow-lg"), "{:?}", result.classes);
    }

    #[test]
    fn sub_compound_variants_are_compiled_statically_in_the_sub_only() {
        let src = r#"
const Card = tw.article({
  base: `p-5`,
  compoundVariants: [{ kind: "x", class: `PARENT-COMPOUND` }],
  sub: {
    "span:status": {
      base: `rounded-full`,
      variants: { status: { menunggu: `bg-amber-100`, selesai: `bg-emerald-100` } },
      compoundVariants: [{ status: "menunggu", urgent: true, class: `ring-2 ring-amber-300` }],
    },
  },
});
"#;
        let result = transform_source(src.to_string(), None);
        assert!(result.code.contains("_Tw_Card_status"), "{}", result.code);
        let (parent, sub_part) = result.code.split_once("_c.status").expect(&result.code);
        // compound induk hanya di induk, compound sub hanya di sub
        assert!(parent.contains("PARENT-COMPOUND"), "{}", result.code);
        assert!(!sub_part.contains("PARENT-COMPOUND"), "{}", result.code);
        assert!(!parent.contains("ring-amber-300"), "{}", result.code);
        assert!(
            sub_part.contains(r#"if (props.status === "menunggu" && props.urgent === true) _sc.push("ring-2 ring-amber-300");"#),
            "{}",
            result.code
        );
        // `urgent` bukan variant → tidak dihapus dari props; `status` dihapus
        assert!(sub_part.contains("delete _sp.status;"), "{}", result.code);
        assert!(!sub_part.contains("delete _sp.urgent;"), "{}", result.code);
        assert!(result.classes.iter().any(|c| c == "ring-amber-300"), "{:?}", result.classes);
    }

    #[test]
    fn remove_obj_section_strips_only_the_named_block() {
        let src = r#"base: `a`, sub: { x: { base: `b`, variants: { v: { k: `c` } } } }, variants: { size: { sm: `d` } }"#;
        let top = remove_obj_section(src, "sub");
        assert!(!top.contains("variants: { v:"), "{}", top);
        assert!(!top.contains("`b`"), "{}", top);
        assert!(top.contains("base: `a`"), "{}", top);
        assert!(top.contains("size: { sm: `d` }"), "{}", top);
        // key yang tidak ada → tidak berubah
        assert_eq!(remove_obj_section("base: `a`", "sub"), "base: `a`");
        // `sub:` di tengah kata tidak ikut terhapus
        assert_eq!(remove_obj_section("subsub: { x: `y` }", "sub"), "subsub: { x: `y` }");
    }

    #[test]
    fn object_config_with_sub_variants_is_compiled_statically() {
        let src = r#"
const ComplaintCard = tw.article({
  base: `rounded-xl p-5`,
  sub: {
    "span:status": {
      base: `mt-4 rounded-full`,
      variants: { status: { menunggu: `bg-amber-100 text-amber-700`, selesai: `bg-emerald-100` } },
    },
  },
});
"#;
        let result = transform_source(src.to_string(), None);
        assert!(result.changed, "{}", result.code);
        assert!(result.code.contains("_Tw_ComplaintCard_status"), "{}", result.code);

        // Variants harus ada di komponen SUB, bukan di komponen induk.
        let (parent, sub_part) = result
            .code
            .split_once("_c.status")
            .expect("sub status harus di-emit sebagai _c.status");
        assert!(
            !parent.contains("props.status"),
            "induk tidak boleh memakai variants milik sub:\n{}",
            result.code
        );
        assert!(
            sub_part.contains(r#"if (props.status === "menunggu") _sc.push("bg-amber-100 text-amber-700");"#),
            "{}",
            result.code
        );
        assert!(sub_part.contains(r#"if (props.status === "selesai") _sc.push("bg-emerald-100");"#), "{}", result.code);
        // prop variant tidak diteruskan ke DOM, tag sesuai prefix
        assert!(sub_part.contains("delete _sp.status;"), "{}", result.code);
        assert!(sub_part.contains(r#"React.createElement("span""#), "{}", result.code);
        // class sub variants masuk safelist
        assert!(result.classes.iter().any(|c| c == "bg-amber-100"), "{:?}", result.classes);
        assert!(result.classes.iter().any(|c| c == "bg-emerald-100"), "{:?}", result.classes);
    }

    #[test]
    fn sub_default_variants_use_nullish_coalescing() {
        let src = r#"
const Card = tw.article({
  base: `p-5`,
  sub: {
    "span:status": {
      base: `rounded-full`,
      variants: { status: { menunggu: `bg-amber-100`, selesai: `bg-emerald-100` } },
      defaultVariants: { status: "menunggu" },
    },
  },
});
"#;
        let result = transform_source(src.to_string(), None);
        assert!(
            result.code.contains(r#"if ((props.status ?? "menunggu") === "menunggu")"#),
            "{}",
            result.code
        );
    }

    #[test]
    fn parent_does_not_steal_sub_variants_or_base_regardless_of_order() {
        // `sub` ditulis SEBELUM variants/base induk: pencarian lama menyisir seluruh
        // teks sehingga variants/base sub terbaca sebagai milik induk.
        let src = r#"
const Card = tw.article({
  sub: { "span:status": { base: `SUBBASE`, variants: { status: { menunggu: `bg-amber-100` } } } },
  variants: { size: { sm: `p-2`, lg: `p-6` } },
  base: `PARENTBASE`,
});
"#;
        let result = transform_source(src.to_string(), None);
        let (parent, sub_part) = result.code.split_once("_c.status").expect(&result.code);
        assert!(parent.contains("PARENTBASE"), "{}", result.code);
        assert!(!parent.contains("SUBBASE"), "{}", result.code);
        assert!(parent.contains(r#"props.size === "sm""#), "{}", result.code);
        assert!(!parent.contains("props.status"), "{}", result.code);
        assert!(sub_part.contains("SUBBASE"), "{}", result.code);
        assert!(sub_part.contains(r#"props.status === "menunggu""#), "{}", result.code);
    }

    #[test]
    fn parent_without_base_does_not_inherit_sub_base() {
        let src = r#"
const Card = tw.div({
  variants: { size: { sm: `p-2` } },
  sub: { "span:tag": { base: `SUBBASE` } },
});
"#;
        let result = transform_source(src.to_string(), None);
        let (parent, _) = result.code.split_once("_c.tag").expect(&result.code);
        assert!(!parent.contains("SUBBASE"), "{}", result.code);
    }

    #[test]
    fn object_config_with_sub_sizes_is_not_statically_rewritten() {
        // `Plain` ikut di file yang sama agar `changed == true` (jika tidak ada
        // rewrite sama sekali, transform_source mengembalikan classes kosong).
        let src = r#"
const Plain = tw.div({ base: `p-1` });
const ComplaintCard = tw.article({
  base: `rounded-xl p-5`,
  sub: {
    "span:status": {
      base: `mt-4`,
      variants: { status: { menunggu: `bg-amber-100` } },
      sizes: { sm: `text-sm`, lg: `text-lg` },
    },
  },
});
"#;
        let result = transform_source(src.to_string(), None);
        // sizes sub belum dikompilasi statis → runtime JS yang menangani.
        assert!(!result.code.contains("_Tw_ComplaintCard"), "{}", result.code);
        assert!(result.code.contains("tw.article("), "{}", result.code);
        // Komponen biasa di file yang sama tetap di-rewrite.
        assert!(result.code.contains("_Tw_Plain"), "{}", result.code);
        // Class tetap masuk safelist (variants + sizes).
        assert!(result.classes.iter().any(|c| c == "bg-amber-100"), "{:?}", result.classes);
        assert!(result.classes.iter().any(|c| c == "text-lg"), "{:?}", result.classes);
    }

    #[test]
    fn object_config_with_plain_sub_is_still_statically_rewritten() {
        let src = r#"
const Card = tw.article({
  base: `rounded-xl p-5`,
  sub: { "h2:title": `text-xl font-semibold` },
});
"#;
        let result = transform_source(src.to_string(), None);
        assert!(result.code.contains("_Tw_Card"), "jalur statis harus tetap jalan:\n{}", result.code);
        // Emit sub tanpa variants tidak berubah bentuknya.
        assert!(result.code.contains("var _sp = Object.assign({}, props); delete _sp.className;"), "{}", result.code);
    }

    #[test]
    fn parse_default_variants_keeps_boolean_and_number_literals() {
        let d = parse_default_variants(r#" tone: "primary", full: true, off: false, level: 2, mix: 'x', t: `y` "#);
        assert_eq!(d["tone"], "primary");
        assert_eq!(d["full"], "true");
        assert_eq!(d["off"], "false");
        assert_eq!(d["level"], "2");
        assert_eq!(d["mix"], "x");
        assert_eq!(d["t"], "y");
    }

    #[test]
    fn boolean_and_numeric_variant_keys_compare_through_string() {
        let src = r#"
export const Alert = tw.div({
    base: `p-3`,
    variants: {
        tone: { primary: `bg-indigo-600`, ghost: `border-slate-200` },
        full: { true: `w-full`, false: `px-3` },
        level: { 1: `text-sm`, 2: `text-lg` },
    },
    defaultVariants: { tone: "primary", full: true, level: 2 },
});
"#;
        let result = transform_source(src.to_string(), None);
        // boolean/angka: default ikut terbaca dan dibandingkan via String()
        assert!(result.code.contains(r#"if (String(props.full ?? "true") === "true") _cls.push("w-full");"#), "{}", result.code);
        assert!(result.code.contains(r#"if (String(props.full ?? "true") === "false") _cls.push("px-3");"#), "{}", result.code);
        assert!(result.code.contains(r#"if (String(props.level ?? "2") === "2") _cls.push("text-lg");"#), "{}", result.code);
        // variant ber-key teks tidak berubah bentuk
        assert!(result.code.contains(r#"if ((props.tone ?? "primary") === "primary")"#), "{}", result.code);
    }

    #[test]
    fn sub_boolean_variant_defaults_and_comparison_match_runtime() {
        let src = r#"
export const Card = tw.article({
  base: `p-5`,
  sub: {
    "span:badge": {
      base: `rounded`,
      variants: { active: { true: `bg-green-100`, false: `bg-slate-100` } },
      defaultVariants: { active: true },
    },
  },
});
"#;
        let result = transform_source(src.to_string(), None);
        let (_, sub_part) = result.code.split_once("_c.badge").expect(&result.code);
        assert!(sub_part.contains(r#"if (String(props.active ?? "true") === "true") _sc.push("bg-green-100");"#), "{}", result.code);
        assert!(sub_part.contains(r#"if (String(props.active ?? "true") === "false") _sc.push("bg-slate-100");"#), "{}", result.code);
    }

    #[test]
    fn config_has_non_literal_values_detects_variables_and_ignores_literals() {
        // semua literal → bukan non-literal
        assert!(!config_has_non_literal_values(
            r#"base: `a b`, variants: { tone: { primary: "x", 'ghost': `y` }, full: { true: `w`, false: `p` } },
               defaultVariants: { tone: "primary", full: true, level: 2 },
               compoundVariants: [{ tone: "a", class: `c` }], sub: { "h2:title": `t`, box: { tag: "div", base: `b` } }"#
        ));
        // komentar tidak dihitung
        assert!(!config_has_non_literal_values("base: `a`, // pakai fieldStyle nanti\n /* variabel */ states: { e: `b` }"));
        // `${}` di dalam template literal adalah bagian string (ditangani dynamic), bukan non-literal
        assert!(!config_has_non_literal_values("base: `bg-[${bg}] p-2`"));
        // nama variabel, penggabungan, spread, shorthand → non-literal
        assert!(config_has_non_literal_values("base: fieldStyle, states: { e: `x` }"));
        assert!(config_has_non_literal_values(r#"base: fieldStyle + " min-h-24""#));
        assert!(config_has_non_literal_values("base: `a`, ...shared"));
        assert!(config_has_non_literal_values("base, states: { e: `x` }"));
        assert!(config_has_non_literal_values("base: `a`, variants: { tone: { primary: primaryCls } }"));
        assert!(config_has_non_literal_values("base: cx(`a`, `b`)"));
    }

    #[test]
    fn non_literal_config_values_are_not_statically_rewritten() {
        // Sebelumnya: A/B/C menghasilkan `_cls = [""]` atau class berisi teks "${fieldStyle}".
        let src = r#"
const fieldStyle = `w-full rounded-lg border border-slate-200 text-sm`;
export const A = tw.input({ base: fieldStyle, states: { error: `border-red-400 bg-red-50` } });
export const B = tw.select({ base: `${fieldStyle} bg-white`, states: { error: `border-red-400` } });
export const C = tw.textarea({ base: fieldStyle + " min-h-24", states: { error: `border-red-400` } });
export const E = tw.input({ base: `w-full rounded-lg`, states: { error: `border-red-400 bg-red-50` } });
"#;
        let result = transform_source(src.to_string(), None);
        // A, B, C dilewati → tetap `tw.x(` di source agar runtime JS yang mengevaluasi.
        assert!(result.code.contains("tw.input({ base: fieldStyle"), "{}", result.code);
        assert!(result.code.contains("tw.select("), "{}", result.code);
        assert!(result.code.contains("tw.textarea("), "{}", result.code);
        assert!(!result.code.contains("_Tw_A("), "{}", result.code);
        assert!(!result.code.contains("_Tw_B("), "{}", result.code);
        assert!(!result.code.contains("_Tw_C("), "{}", result.code);
        // Tidak boleh ada class berisi teks "${...}" atau class kosong dari komponen yang dilewati.
        assert!(!result.code.contains("_cls = [\"${"), "{}", result.code);
        assert!(!result.code.contains("_cls = [\"\"]"), "{}", result.code);
        // E (literal murni) tetap dikompilasi statis.
        assert!(result.code.contains("_Tw_E"), "{}", result.code);
    }

    #[test]
    fn supported_dynamic_arbitrary_values_are_still_compiled() {
        // `bg-[${bg}]` adalah fitur dynamic yang didukung → tidak boleh ikut dilewati.
        let src = r#"
const Button = tw.button({
  base: `px-4 py-2 bg-[${bg}] text-[${textColor}]`,
  variants: { size: { sm: `text-sm`, lg: `text-lg` } },
});
"#;
        let result = transform_source(src.to_string(), None);
        assert!(result.code.contains("_Tw_Button"), "{}", result.code);
        assert!(!result.code.contains("${"), "{}", result.code);
    }

    #[test]
    fn states_are_truthiness_based_and_removed_from_dom_props() {
        // Kontrak yang dipakai tipe `StateValue` (types.ts): state aktif bila `props.x` truthy,
        // jadi string pesan, objek (FieldError), dan boolean semuanya valid, dan prop state
        // tidak boleh diteruskan ke elemen DOM.
        let src = r#"
export const Card = tw.section({
  base: `rounded-xl border`,
  states: { error: `ring-2 ring-red-100`, loading: `opacity-60` },
});
"#;
        let result = transform_source(src.to_string(), None);
        assert!(result.code.contains(r#"if (props.error) _cls.push("ring-2 ring-red-100");"#), "{}", result.code);
        assert!(result.code.contains(r#"if (props.loading) _cls.push("opacity-60");"#), "{}", result.code);
        assert!(result.code.contains("delete _p.error;"), "{}", result.code);
        assert!(result.code.contains("delete _p.loading;"), "{}", result.code);
        // tidak ada perbandingan ketat terhadap `true` yang menolak string/objek
        assert!(!result.code.contains("props.error === true"), "{}", result.code);
    }
}
