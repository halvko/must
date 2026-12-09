//! The interpreter's host: the functions an `extern` item can reach when the
//! program runs here (E8). Keyed by the `(provider, foreign name)` pair the
//! declaration names, the same pair a wasm module imports.
//!
//! Every host function has one signature, a [`HostSig`], and `extern_call`
//! compares the DECLARATION to it exactly before the function reads or
//! writes anything: the declaration is the user's claim about a host they
//! cannot see, and the interpreter's typed memory cannot tell a byte buffer
//! from any other buffer by looking at it.

use hir::{ExprId, ExternLink, IntKind, ItemLoc, Ty};

use super::{Machine, Mode};
use crate::{EvalError, EvalErrorKind, Value};

/// WASI preview 1's import module.
const WASI: &str = "wasi_snapshot_preview1";

/// A host function: the call, with the declaration it was reached through.
/// It runs only after the declaration matched its [`HostSig`] exactly.
type HostFn<'db, M> = fn(&mut Machine<'db, M>, &Call<'_>, Vec<Value>) -> Result<Called, EvalError>;

/// How a host function call ended.
pub(super) enum Called {
    /// It returned this value to its caller.
    Returned(Value),
    /// It ended the program with this exit status (`proc_exit`).
    Exited(u32),
}

/// One host function's signature, as Must types: an `extern` item reaching
/// it must be declared with exactly this type, stated once per function
/// rather than checked by hand in each body. WASI's functions take WASI's
/// own types; `must.read` takes ours.
struct HostSig {
    unsafe_to_call: bool,
    params: &'static [Shape],
    ret: Shape,
}

/// A type in a [`HostSig`].
enum Shape {
    Int(IntKind),
    /// `T.&raw`.
    Raw(&'static Shape),
    /// A record of exactly these fields, named so in messages: WASI's
    /// `iovec` (`fd_read`) and `ciovec` (`fd_write`).
    // TODO: halvko/must#304: an `extern(ordered) struct` with `buf` first
    // once fixed layout lands; a plain record has no field order to check.
    Record {
        name: &'static str,
        fields: &'static [(&'static str, Shape)],
    },
    /// `!`.
    Never,
}

const U8: Shape = Shape::Int(IntKind::U8);
const U16: Shape = Shape::Int(IntKind::U16);
const U32: Shape = Shape::Int(IntKind::U32);
const USIZE: Shape = Shape::Int(IntKind::Usize);
const ISIZE: Shape = Shape::Int(IntKind::Isize);

/// The fields of WASI's `iovec` and `ciovec`, which `iovecs` reads.
// TODO: halvko/must#305: WASI's `size` is pointer-width; take `usize` once it is 32-bit on wasm.
const IOVEC_FIELDS: &[(&str, Shape)] = &[("buf", Shape::Raw(&U8)), ("buf_len", U32)];

/// `fd_read`: `(fd, iovs, iovs_len, nread) -> errno`.
const FD_READ: HostSig = HostSig {
    unsafe_to_call: true,
    params: &[
        U32,
        Shape::Raw(&Shape::Record {
            name: "Iovec",
            fields: IOVEC_FIELDS,
        }),
        // TODO: halvko/must#305: `iovs_len` and the count are WASI's `size`, so `usize`.
        U32,
        Shape::Raw(&U32),
    ],
    ret: U16,
};

/// `fd_write`: `(fd, iovs, iovs_len, nwritten) -> errno`, over WASI's
/// read-only `ciovec`.
const FD_WRITE: HostSig = HostSig {
    unsafe_to_call: true,
    params: &[
        U32,
        Shape::Raw(&Shape::Record {
            name: "Ciovec",
            fields: IOVEC_FIELDS,
        }),
        // TODO: halvko/must#305: `iovs_len` and the count are WASI's `size`, so `usize`.
        U32,
        Shape::Raw(&U32),
    ],
    ret: U16,
};

/// Every `(provider, foreign name)` pair this interpreter provides. An
/// `extern` item naming any other pair is refused when it is called, not
/// when it is declared: a program may declare what it never reaches.
fn host_functions<'db, M: Mode>() -> [(&'static str, &'static str, HostSig, HostFn<'db, M>); 4] {
    [
        (
            "must",
            "read",
            HostSig {
                unsafe_to_call: true,
                params: &[Shape::Raw(&U8), USIZE],
                ret: ISIZE,
            },
            Machine::host_read,
        ),
        (WASI, "fd_read", FD_READ, Machine::wasi_fd_read),
        (WASI, "fd_write", FD_WRITE, Machine::wasi_fd_write),
        (
            WASI,
            "proc_exit",
            HostSig {
                unsafe_to_call: false,
                params: &[U32],
                ret: Shape::Never,
            },
            Machine::wasi_proc_exit,
        ),
    ]
}

impl HostSig {
    /// Whether a declaration of `sig` may reach this function: the types
    /// exactly, and `unsafe` wherever the host needs it. A safe function may
    /// also be declared `unsafe`: that only asks more of its callers.
    fn accepts(&self, db: &dyn base_db::Db, sig: &hir::FnTy) -> bool {
        (sig.unsafe_to_call() || !self.unsafe_to_call)
            && sig.params.len() == self.params.len()
            && (self.params.iter().zip(&sig.params)).all(|(shape, ty)| shape.accepts(db, ty))
            && self.ret.accepts(db, &sig.ret)
    }

    /// The signature as Must source, for messages.
    fn display(&self) -> String {
        let params: Vec<String> = self.params.iter().map(Shape::display).collect();
        let safety = if self.unsafe_to_call { "unsafe " } else { "" };
        let mut text = format!(
            "`{safety}fn({}) -> {}`",
            params.join(", "),
            self.ret.display()
        );
        if let Some((name, fields)) = self.params.iter().find_map(Shape::record) {
            let fields: Vec<String> = (fields.iter())
                .map(|(field, shape)| format!("{field}: {}", shape.display()))
                .collect();
            text.push_str(&format!(
                " where `{name}` is `struct {{ {} }}`",
                fields.join(", ")
            ));
        }
        text
    }
}

impl Shape {
    fn accepts(&self, db: &dyn base_db::Db, ty: &Ty) -> bool {
        match (self, ty) {
            (Shape::Int(kind), Ty::Int(other)) => kind == other,
            (Shape::Raw(pointee), Ty::RawPtr { pointee: other }) => pointee.accepts(db, other),
            (Shape::Record { fields, .. }, _) => record_accepts(db, fields, ty),
            (Shape::Never, Ty::Never) => true,
            _ => false,
        }
    }

    /// The record this shape holds, if any: its name and fields.
    fn record(&self) -> Option<(&'static str, &'static [(&'static str, Shape)])> {
        match self {
            Shape::Record { name, fields } => Some((name, fields)),
            Shape::Raw(pointee) => pointee.record(),
            Shape::Int(_) | Shape::Never => None,
        }
    }

    fn display(&self) -> String {
        match self {
            Shape::Int(kind) => Ty::Int(*kind).display(),
            Shape::Raw(pointee) => format!("{}.&raw", pointee.display()),
            Shape::Record { name, .. } => (*name).to_owned(),
            Shape::Never => "!".to_owned(),
        }
    }
}

/// Whether `ty` is a record of exactly `fields`, by name.
fn record_accepts(db: &dyn base_db::Db, fields: &[(&str, Shape)], ty: &Ty) -> bool {
    let record = match ty {
        Ty::Record(record) => record.clone(),
        Ty::Named(named) => match hir::type_underlying_for(db, named) {
            Some(Ty::Record(record)) => record,
            _ => return false,
        },
        _ => return false,
    };
    record.fields.len() == fields.len()
        && fields.iter().all(|(name, shape)| {
            (record.fields.iter()).any(|(field, ty)| field == name && shape.accepts(db, ty))
        })
}

/// WASI's `errno` values the host answers with.
const ERRNO_SUCCESS: i128 = 0;
const ERRNO_BADF: i128 = 8;
const ERRNO_IO: i128 = 29;

/// The `extern` item being called, as the host functions see it.
struct Call<'a> {
    /// The declaring item's name, for messages.
    name: &'a str,
    link: &'a ExternLink,
    loc: &'a ItemLoc,
    origin: ExprId,
}

impl Call<'_> {
    fn at(&self) -> Option<(ItemLoc, ExprId)> {
        Some((self.loc.clone(), self.origin))
    }

    /// The foreign name, which names the host function in range messages.
    fn what(&self) -> &str {
        &self.link.name
    }

    /// A host function reached with a declaration its contract does not
    /// accept: a mismatch between the DECLARATION and the host, not an
    /// internal error.
    fn signature_error(&self, expected: &str) -> EvalError {
        EvalError {
            kind: EvalErrorKind::Runtime,
            message: format!(
                "the `extern` item `{}` was declared with a signature this host \
                 does not provide for `{}`; it provides {expected}",
                self.name, self.link
            ),
            origin: self.at(),
            notes: Vec::new(),
        }
    }
}

impl<M: Mode> Machine<'_, M> {
    /// Calls an `extern` item: the host function its link names, or a
    /// refusal naming the link and what this host provides.
    pub(super) fn extern_call(
        &mut self,
        f: &mir::ExternFn,
        args: Vec<Value>,
        loc: &ItemLoc,
        origin: ExprId,
    ) -> Result<Called, EvalError> {
        let name = f.decl.display_name();
        // Defense in depth, the same split `print` and `read_line` have:
        // const-check plants the trap it can see, this is the machine's own
        // guarantee that compile-time evaluation never reaches a host.
        if self.const_depth > 0 {
            return Err(EvalError {
                kind: EvalErrorKind::NotConst,
                message: hir::diag::extern_call_in_const(name),
                origin: Some((loc.clone(), origin)),
                notes: Vec::new(),
            });
        }
        let call = Call {
            name,
            link: &f.link,
            loc,
            origin,
        };
        let functions = host_functions::<M>();
        let found = (functions.iter())
            .find(|(provider, name, _, _)| f.link.lib == *provider && f.link.name == *name);
        if let Some((_, _, sig, host_fn)) = found {
            if !sig.accepts(self.db, &f.sig) {
                return Err(call.signature_error(&sig.display()));
            }
            return host_fn(self, &call, args);
        }
        let provided: Vec<String> = functions
            .iter()
            .map(|(provider, name, _, _)| format!("`{provider}.{name}`"))
            .collect();
        Err(EvalError {
            kind: EvalErrorKind::Runtime,
            message: format!(
                "no host implementation for `{}` (the `extern` item `{name}`); \
                 the interpreter provides {}",
                f.link,
                provided.join(", ")
            ),
            origin: Some((loc.clone(), origin)),
            notes: Vec::new(),
        })
    }

    /// `must.read(buf: u8.&raw, len: usize) -> isize`: fills `buf` with up
    /// to `len` bytes of input, one `u8` element each, and answers the
    /// count (`0` at end of input, `-errno` on failure).
    fn host_read(&mut self, call: &Call<'_>, args: Vec<Value>) -> Result<Called, EvalError> {
        let [buf, len] = args.as_slice() else {
            return Err(self.wrong_arity(call));
        };
        let len = u128::try_from(self.int_arg(len, call)?).unwrap_or(0);
        // Judged as a write, for the full request, before any input is
        // drawn: a read that consumed input and then trapped would have
        // eaten bytes nobody can get back.
        self.judge_write_range(buf, len, call.what(), "buffer", call.loc, call.origin)?;
        let count = self.fill(buf, len, "buffer", call)?;
        Ok(Called::Returned(int_value(
            IntKind::Isize,
            i128::from(count),
        )))
    }

    /// `wasi_snapshot_preview1.fd_read(fd, iovs, iovs_len, nread) -> errno`:
    /// reads standard input (descriptor 0) into each buffer in turn,
    /// stopping at the first that is not filled, and stores the total.
    fn wasi_fd_read(&mut self, call: &Call<'_>, args: Vec<Value>) -> Result<Called, EvalError> {
        let [fd, iovs, iovs_len, nread] = args.as_slice() else {
            return Err(self.wrong_arity(call));
        };
        if self.int_arg(fd, call)? != 0 {
            return Ok(Called::Returned(errno(ERRNO_BADF)));
        }
        let buffers = self.iovecs(iovs, iovs_len, call)?;
        // Every destination is judged as a write, in full, before any input
        // is drawn.
        self.judge_write_range(nread, 1, call.what(), "nread", call.loc, call.origin)?;
        for (buf, len) in &buffers {
            self.judge_write_range(buf, *len, call.what(), "buf", call.loc, call.origin)?;
        }
        let mut total: i128 = 0;
        for (buf, len) in &buffers {
            let count = self.fill(buf, *len, "buf", call)?;
            if count < 0 {
                return Ok(Called::Returned(errno(ERRNO_IO)));
            }
            total += i128::from(count);
            // A short read is not end of input, but it is all there is now.
            if u128::try_from(count).unwrap_or(0) < *len {
                break;
            }
        }
        self.store_count(nread, total, "nread", call)?;
        Ok(Called::Returned(errno(ERRNO_SUCCESS)))
    }

    /// `wasi_snapshot_preview1.fd_write(fd, iovs, iovs_len, nwritten) ->
    /// errno`: writes each buffer in turn to standard output (descriptor 1)
    /// or standard error (descriptor 2), and stores the total.
    fn wasi_fd_write(&mut self, call: &Call<'_>, args: Vec<Value>) -> Result<Called, EvalError> {
        let [fd, iovs, iovs_len, nwritten] = args.as_slice() else {
            return Err(self.wrong_arity(call));
        };
        let fd = u32::try_from(self.int_arg(fd, call)?).unwrap_or(u32::MAX);
        let buffers = self.iovecs(iovs, iovs_len, call)?;
        self.judge_write_range(nwritten, 1, call.what(), "nwritten", call.loc, call.origin)?;
        let mut bytes = Vec::new();
        for (buf, len) in &buffers {
            for element in self.read_range(buf, *len, call.what(), "buf", call.loc, call.origin)? {
                match element {
                    Value::Int(hir::IntValue::U8(byte)) => bytes.push(byte),
                    Value::Uninit => return Err(self.uninit_read(call.loc, call.origin)),
                    other => return Err(self.ill_typed("a `u8`", &other, call.loc, call.origin)),
                }
            }
        }
        let written = self.mode.write(fd, &bytes).map_err(|err| EvalError {
            origin: call.at(),
            ..err
        })?;
        if written.is_none() {
            return Ok(Called::Returned(errno(ERRNO_BADF)));
        }
        let total = i128::try_from(bytes.len()).unwrap_or(i128::MAX);
        self.store_count(nwritten, total, "nwritten", call)?;
        Ok(Called::Returned(errno(ERRNO_SUCCESS)))
    }

    /// `wasi_snapshot_preview1.proc_exit(rval)`: the run ends here, with
    /// `rval` as its exit status ([`Called::Exited`]).
    fn wasi_proc_exit(&mut self, call: &Call<'_>, args: Vec<Value>) -> Result<Called, EvalError> {
        let [status] = args.as_slice() else {
            return Err(self.wrong_arity(call));
        };
        let status = u32::try_from(self.int_arg(status, call)?).unwrap_or(u32::MAX);
        Ok(Called::Exited(status))
    }

    /// Reads the `iovs_len` iovecs at `iovs`: each buffer and its length.
    fn iovecs(
        &mut self,
        iovs: &Value,
        iovs_len: &Value,
        call: &Call<'_>,
    ) -> Result<Vec<(Value, u128)>, EvalError> {
        let n = u128::try_from(self.int_arg(iovs_len, call)?).unwrap_or(0);
        let records = self.read_range(iovs, n, call.what(), "iovs", call.loc, call.origin)?;
        let mut buffers = Vec::new();
        for record in records {
            let fields = match record {
                Value::Record { fields } => fields,
                Value::Uninit => return Err(self.uninit_read(call.loc, call.origin)),
                other => {
                    return Err(self.ill_typed("an iovec record", &other, call.loc, call.origin));
                }
            };
            let field = |name: &str| fields.iter().find(|(n, _)| n == name).map(|(_, v)| v);
            let (Some(buf), Some(len)) = (field("buf"), field("buf_len")) else {
                return Err(self.internal_error(
                    "an iovec record without its `buf` and `buf_len` fields".to_owned(),
                    call.at(),
                ));
            };
            if matches!(buf, Value::Uninit) || matches!(len, Value::Uninit) {
                return Err(self.uninit_read(call.loc, call.origin));
            }
            let len = u128::try_from(self.int_arg(len, call)?).unwrap_or(0);
            buffers.push((buf.clone(), len));
        }
        Ok(buffers)
    }

    /// Reads up to `len` bytes of standard input into the `u8` buffer at
    /// `buf`, which the caller has judged as a write. Answers the host's
    /// count: the bytes written, or a negative `-errno`.
    fn fill(
        &mut self,
        buf: &Value,
        len: u128,
        role: &str,
        call: &Call<'_>,
    ) -> Result<i64, EvalError> {
        let mut bytes = Vec::new();
        let count = self
            .mode
            .read(&mut bytes, usize::try_from(len).unwrap_or(usize::MAX))?;
        if !bytes.is_empty() {
            // A short read fills a PREFIX of the judged range.
            let elements = bytes
                .into_iter()
                .map(|byte| Value::Int(hir::IntValue::U8(byte)))
                .collect();
            self.write_range(buf, elements, call.what(), role, call.loc, call.origin)?;
        }
        Ok(count)
    }

    /// Stores `count` through the `u32` pointer `dst`.
    fn store_count(
        &mut self,
        dst: &Value,
        count: i128,
        role: &str,
        call: &Call<'_>,
    ) -> Result<(), EvalError> {
        let Some(value) = hir::IntValue::new(IntKind::U32, count) else {
            return Err(EvalError {
                kind: EvalErrorKind::Runtime,
                message: format!(
                    "the host `{}` moved {count} bytes, which does not fit a `u32`",
                    call.link
                ),
                origin: call.at(),
                notes: Vec::new(),
            });
        };
        self.write_range(
            dst,
            vec![Value::Int(value)],
            call.what(),
            role,
            call.loc,
            call.origin,
        )
    }

    fn int_arg(&self, value: &Value, call: &Call<'_>) -> Result<i128, EvalError> {
        match value {
            Value::Int(int) => Ok(int.to_i128()),
            other => Err(self.ill_typed("an integer", other, call.loc, call.origin)),
        }
    }

    fn wrong_arity(&self, call: &Call<'_>) -> EvalError {
        self.internal_error(
            format!(
                "the host `{}` was called with the wrong number of arguments",
                call.link
            ),
            call.at(),
        )
    }
}

/// A count the host chose, as a `kind` integer that holds it.
fn int_value(kind: IntKind, value: i128) -> Value {
    Value::Int(hir::IntValue::new(kind, value).expect("the host answers what the type holds"))
}

/// A WASI `errno`, a `u16`.
fn errno(value: i128) -> Value {
    int_value(IntKind::U16, value)
}
