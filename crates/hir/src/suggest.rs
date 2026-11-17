//! The text a diagnostic suggests writing, shared by its message (rendered
//! in [`crate::infer`]) and its fix (built in [`crate`]'s `file_diagnostics`),
//! so the two always propose the same edit.

use crate::capability::MustConsume;
use crate::ty::Ty;

/// A value a suggested pattern binds by name rather than skipping: its
/// binder, and why it must be consumed.
pub(crate) type MustBind = (String, MustConsume);

/// The payload text a pattern for variant `name` writes to match any of
/// its values (nothing for no payload): `_` per value, except a value that
/// must be consumed (`Some` in `must_consume`) is bound by name (`circle`,
/// `circle2`). Also returns the values so bound.
pub(crate) fn variant_payload_pattern(
    name: &str,
    must_consume: &[Option<MustConsume>],
) -> (String, Vec<MustBind>) {
    if must_consume.is_empty() {
        return (String::new(), Vec::new());
    }
    let mut binder = snake_case(name);
    if syntax::SyntaxKind::from_keyword(&binder).is_some() {
        binder.push('_');
    }
    let several = must_consume.iter().filter(|m| m.is_some()).count() > 1;
    let mut bound = Vec::new();
    let parts: Vec<String> = (must_consume.iter().enumerate())
        .map(|(i, must)| match must {
            None => "_".to_owned(),
            Some(blame) => {
                let name = if several {
                    format!("{binder}{}", i + 1)
                } else {
                    binder.clone()
                };
                bound.push((name.clone(), blame.clone()));
                name
            }
        })
        .collect();
    (format!("({})", parts.join(", ")), bound)
}

/// Why the values in `bound` may not be skipped, in the words of the `..`
/// and `_` refusals: a value whose type must be consumed, or one of a
/// rigid parameter that may be such a type (with the bound as the other
/// way out).
pub(crate) fn must_bind_reasons(bound: &[MustBind]) -> String {
    let mut reasons = Vec::new();
    let declared: Vec<String> = (bound.iter())
        .filter(|(_, blame)| *blame == MustConsume::Declared)
        .map(|(name, _)| format!("`{name}`"))
        .collect();
    if !declared.is_empty() {
        reasons.push(format!("{} must be consumed", declared.join(", ")));
    }
    let mut params: Vec<&str> = Vec::new();
    for param in bound.iter().filter_map(|(_, blame)| match blame {
        MustConsume::Param(param) => Some(&**param),
        MustConsume::Declared => None,
    }) {
        if !params.contains(&param) {
            params.push(param);
        }
    }
    for param in params {
        reasons.push(format!(
            "{}, or {}",
            crate::diag::leak_reason(param),
            crate::diag::forget_advice(param)
        ));
    }
    reasons.join("; ")
}

/// `FullBox` as a binding name: `full_box`.
fn snake_case(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// What a record pattern that leaves `fields` unmentioned should add: the
/// fields that must be consumed, bound by name (`..` may not skip them),
/// and whether `..` follows for the rest.
pub(crate) fn missing_fields_plan<'a>(
    fields: &[(String, Ty)],
    must_consume: &'a [MustBind],
) -> (Vec<&'a str>, bool) {
    let bind: Vec<&str> = must_consume.iter().map(|(name, _)| name.as_str()).collect();
    let rest = bind.len() < fields.len();
    (bind, rest)
}
