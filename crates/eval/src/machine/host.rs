//! The interpreter's host: the functions an `extern` item can reach when the
//! program runs here (E8). Keyed by the `(provider, foreign name)` pair the
//! declaration names, the same pair a wasm module imports.
//!
//! Every host function judges the DECLARATION in full before it reads or
//! writes anything: the declaration is the user's claim about a host they
//! cannot see, and the interpreter's typed memory cannot tell a byte buffer
//! from any other buffer by looking at it.

use hir::{ExprId, ExternLink, IntKind, ItemLoc, Ty};

use super::{Machine, Mode};
use crate::{EvalError, EvalErrorKind, Value};

/// WASI preview 1's import module.
const WASI: &str = "wasi_snapshot_preview1";

/// A host function: the call, with the declaration it was reached through.
type HostFn<'db, M> = fn(&mut Machine<'db, M>, &Call<'_>, Vec<Value>) -> Result<Value, EvalError>;

/// Every `(provider, foreign name)` pair this interpreter provides. An
/// `extern` item naming any other pair is refused when it is called, not
/// when it is declared: a program may declare what it never reaches.
fn host_functions<'db, M: Mode>() -> [(&'static str, &'static str, HostFn<'db, M>); 4] {
    [
        ("must", "read", Machine::host_read),
        (WASI, "fd_read", Machine::wasi_fd_read),
        (WASI, "fd_write", Machine::wasi_fd_write),
        (WASI, "proc_exit", Machine::wasi_proc_exit),
    ]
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
    sig: &'a hir::FnTy,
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

// TODO: halvko/must#312: a compiled module passes WASI's 32-bit values as
// `i64`, so a stock WASI engine refuses it; this host accepts WASI's widths.
/// The integer types a 4-byte WASI value may be declared with: `u32` or
/// `i32`, WASI's own width.
fn i32_slot(ty: &Ty) -> Option<IntKind> {
    match ty {
        Ty::Int(kind @ (IntKind::U32 | IntKind::I32)) => Some(*kind),
        _ => None,
    }
}

/// A WASI `errno` result: WASI's own `u16`, or the core `i32` it travels as.
fn errno_slot(ty: &Ty) -> Option<IntKind> {
    match ty {
        Ty::Int(IntKind::U16) => Some(IntKind::U16),
        _ => i32_slot(ty),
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
    ) -> Result<Value, EvalError> {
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
            sig: &f.sig,
            loc,
            origin,
        };
        let functions = host_functions::<M>();
        let found = functions
            .iter()
            .find(|(provider, name, _)| f.link.provider == *provider && f.link.name == *name);
        if let Some((_, _, host_fn)) = found {
            return host_fn(self, &call, args);
        }
        let provided: Vec<String> = functions
            .iter()
            .map(|(provider, name, _)| format!("`{provider}.{name}`"))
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
    fn host_read(&mut self, call: &Call<'_>, args: Vec<Value>) -> Result<Value, EvalError> {
        const SHAPE: &str = "`unsafe fn(u8.&raw, usize) -> isize`";
        let sig = call.sig;
        let [buf_ty, len_ty] = sig.params.as_slice() else {
            return Err(call.signature_error(SHAPE));
        };
        // `read` writes through its pointer, so it must be declared `unsafe fn`.
        // Only the declared pointee says the buffer holds bytes: a fresh
        // `bool` array and a fresh `u8` array look the same at run time.
        if !sig.unsafe_to_call() || !is_byte_pointer(buf_ty) {
            return Err(call.signature_error(SHAPE));
        }
        if !matches!(len_ty, Ty::Int(IntKind::Usize)) {
            return Err(call.signature_error(SHAPE));
        }
        // The count is a SIGNED MACHINE WORD, `isize` (POSIX's `ssize_t`) or
        // `i64`, built in whichever the declaration asked for.
        let count_kind = match &sig.ret {
            Ty::Int(kind @ (IntKind::Isize | IntKind::I64)) => *kind,
            _ => return Err(call.signature_error(SHAPE)),
        };
        let [buf, len] = args.as_slice() else {
            return Err(self.wrong_arity(call));
        };
        let len = u128::try_from(self.int_arg(len, call)?).unwrap_or(0);
        // Judged as a write, for the full request, before any input is
        // drawn: a read that consumed input and then trapped would have
        // eaten bytes nobody can get back.
        self.judge_write_range(buf, len, call.what(), "buffer", call.loc, call.origin)?;
        let count = self.fill(buf, len, "buffer", call)?;
        Ok(int_value(count_kind, i128::from(count)))
    }

    /// `wasi_snapshot_preview1.fd_read(fd, iovs, iovs_len, nread) -> errno`:
    /// reads standard input (descriptor 0) into each buffer in turn,
    /// stopping at the first that is not filled, and stores the total.
    fn wasi_fd_read(&mut self, call: &Call<'_>, args: Vec<Value>) -> Result<Value, EvalError> {
        const SHAPE: &str = "`unsafe fn(u32, Iovec.&raw, u32, u32.&raw) -> u16` \
                             where `Iovec` is `struct { buf: u8.&raw, buf_len: u32 }`";
        let (iovec, count_kind, errno_kind) = self.judge_iovec_call(call, SHAPE)?;
        let [fd, iovs, iovs_len, nread] = args.as_slice() else {
            return Err(self.wrong_arity(call));
        };
        if self.int_arg(fd, call)? != 0 {
            return Ok(int_value(errno_kind, ERRNO_BADF));
        }
        let buffers = self.iovecs(iovs, iovs_len, &iovec, call)?;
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
                return Ok(int_value(errno_kind, ERRNO_IO));
            }
            total += i128::from(count);
            // A short read is not end of input, but it is all there is now.
            if u128::try_from(count).unwrap_or(0) < *len {
                break;
            }
        }
        self.store_count(nread, count_kind, total, "nread", call)?;
        Ok(int_value(errno_kind, ERRNO_SUCCESS))
    }

    /// `wasi_snapshot_preview1.fd_write(fd, iovs, iovs_len, nwritten) ->
    /// errno`: writes each buffer in turn to standard output (descriptor 1)
    /// or standard error (descriptor 2), and stores the total.
    fn wasi_fd_write(&mut self, call: &Call<'_>, args: Vec<Value>) -> Result<Value, EvalError> {
        const SHAPE: &str = "`unsafe fn(u32, Ciovec.&raw, u32, u32.&raw) -> u16` \
                             where `Ciovec` is `struct { buf: u8.&raw, buf_len: u32 }`";
        let (iovec, count_kind, errno_kind) = self.judge_iovec_call(call, SHAPE)?;
        let [fd, iovs, iovs_len, nwritten] = args.as_slice() else {
            return Err(self.wrong_arity(call));
        };
        let fd = u32::try_from(self.int_arg(fd, call)?).unwrap_or(u32::MAX);
        let buffers = self.iovecs(iovs, iovs_len, &iovec, call)?;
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
            return Ok(int_value(errno_kind, ERRNO_BADF));
        }
        let total = i128::try_from(bytes.len()).unwrap_or(i128::MAX);
        self.store_count(nwritten, count_kind, total, "nwritten", call)?;
        Ok(int_value(errno_kind, ERRNO_SUCCESS))
    }

    /// `wasi_snapshot_preview1.proc_exit(rval)`: the run ends here, with
    /// `rval` as its exit status ([`EvalErrorKind::Exit`]).
    fn wasi_proc_exit(&mut self, call: &Call<'_>, args: Vec<Value>) -> Result<Value, EvalError> {
        const SHAPE: &str = "`fn(u32) -> !`";
        let [status_ty] = call.sig.params.as_slice() else {
            return Err(call.signature_error(SHAPE));
        };
        if i32_slot(status_ty).is_none() || !matches!(call.sig.ret, Ty::Never | Ty::Unit) {
            return Err(call.signature_error(SHAPE));
        }
        let [status] = args.as_slice() else {
            return Err(self.wrong_arity(call));
        };
        // WASI's exit status is a `u32`; a negative `i32` keeps its bits.
        let status = self.int_arg(status, call)?;
        let status = u32::try_from(status).unwrap_or(status as u32);
        Err(EvalError {
            kind: EvalErrorKind::Exit(status),
            message: format!("the program exited with status {status}"),
            origin: call.at(),
            notes: Vec::new(),
        })
    }

    /// Judges an `fd_read`/`fd_write` declaration: `unsafe fn(fd, iovs,
    /// iovs_len, count_out) -> errno`, where each iovec is a record of one
    /// `u8.&raw` and one 4-byte length. Answers the iovec's field names
    /// (buffer, length), the count's integer type and the errno's.
    fn judge_iovec_call(
        &self,
        call: &Call<'_>,
        shape: &str,
    ) -> Result<((String, String), IntKind, IntKind), EvalError> {
        let sig = call.sig;
        let refuse = || call.signature_error(shape);
        let [fd, iovs, iovs_len, count] = sig.params.as_slice() else {
            return Err(refuse());
        };
        // Both read or write through their pointers.
        if !sig.unsafe_to_call() || i32_slot(fd).is_none() || i32_slot(iovs_len).is_none() {
            return Err(refuse());
        }
        let Ty::RawPtr { pointee } = iovs else {
            return Err(refuse());
        };
        let iovec = self.iovec_fields(pointee).ok_or_else(refuse)?;
        let count_kind = match count {
            Ty::RawPtr { pointee } => i32_slot(pointee).ok_or_else(refuse)?,
            _ => return Err(refuse()),
        };
        let errno_kind = errno_slot(&sig.ret).ok_or_else(refuse)?;
        Ok((iovec, count_kind, errno_kind))
    }

    /// The field names of an iovec record: exactly one `u8.&raw` (the
    /// buffer) and one 4-byte integer (its length), told apart by type, so
    /// the names are the declaration's to choose.
    fn iovec_fields(&self, ty: &Ty) -> Option<(String, String)> {
        let record = match ty {
            Ty::Record(record) => record.clone(),
            Ty::Named(named) => match hir::type_underlying_for(self.db, named)? {
                Ty::Record(record) => record,
                _ => return None,
            },
            _ => return None,
        };
        let [(a, a_ty), (b, b_ty)] = record.fields.as_slice() else {
            return None;
        };
        match (is_byte_pointer(a_ty), is_byte_pointer(b_ty)) {
            (true, false) if i32_slot(b_ty).is_some() => Some((a.clone(), b.clone())),
            (false, true) if i32_slot(a_ty).is_some() => Some((b.clone(), a.clone())),
            _ => None,
        }
    }

    /// Reads the `iovs_len` iovecs at `iovs`: each buffer and its length.
    fn iovecs(
        &mut self,
        iovs: &Value,
        iovs_len: &Value,
        (buf_field, len_field): &(String, String),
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
            let (Some(buf), Some(len)) = (field(buf_field), field(len_field)) else {
                return Err(self.internal_error(
                    format!("an iovec record without its `{buf_field}` and `{len_field}` fields"),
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

    /// Stores `count` through the `kind` pointer `dst`.
    fn store_count(
        &mut self,
        dst: &Value,
        kind: IntKind,
        count: i128,
        role: &str,
        call: &Call<'_>,
    ) -> Result<(), EvalError> {
        let Some(value) = hir::IntValue::new(kind, count) else {
            return Err(EvalError {
                kind: EvalErrorKind::Runtime,
                message: format!(
                    "the host `{}` moved {count} bytes, which does not fit the declared `{}`",
                    call.link,
                    Ty::Int(kind).display()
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

fn is_byte_pointer(ty: &Ty) -> bool {
    matches!(ty, Ty::RawPtr { pointee } if matches!(**pointee, Ty::Int(IntKind::U8)))
}

/// `value` as a `kind` integer: a count the host chose for a type that
/// holds it, or an errno, which every accepted type holds.
fn int_value(kind: IntKind, value: i128) -> Value {
    Value::Int(hir::IntValue::new(kind, value).expect("the host answers what the type holds"))
}
