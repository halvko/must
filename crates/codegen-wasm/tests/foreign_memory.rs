//! What a foreign callee sees in the module's memory: the target's byte
//! layout (#307), pinned from the host's side of an `extern` call.

mod harness;

use base_db::RootDatabase;

fn compile(source: &str) -> codegen_wasm::Artifact {
    harness::on_budget(|| {
        let db = RootDatabase::default();
        let loc = harness::prepare(&db, source, "main()");
        codegen_wasm::compile(&db, &loc).expect("compiles")
    })
}

fn memory(caller: &wasmi::Caller<'_, Vec<u8>>) -> wasmi::Memory {
    caller
        .get_export("memory")
        .and_then(wasmi::Extern::into_memory)
        .expect("the module exports its memory")
}

/// Instantiate `artifact` with `define`'s imports and call `main`.
fn run(
    artifact: &codegen_wasm::Artifact,
    define: impl FnOnce(&mut wasmi::Linker<Vec<u8>>),
) -> (i64, Vec<u8>) {
    let engine = wasmi::Engine::default();
    let module = wasmi::Module::new(&engine, &artifact.wasm[..]).expect("validates");
    let mut store = wasmi::Store::new(&engine, Vec::new());
    let mut linker = wasmi::Linker::new(&engine);
    define(&mut linker);
    let instance = linker
        .instantiate_and_start(&mut store, &module)
        .expect("instantiates");
    let main = instance
        .get_typed_func::<(), i64>(&store, "main")
        .expect("entry");
    let result = main.call(&mut store, ()).expect("runs");
    (result, store.data().clone())
}

#[test]
fn an_ordered_struct_is_at_its_declared_offsets() {
    // `offset_of` is the contract: the host finds each field there, in
    // declaration order, at its natural width, with `u32`'s alignment
    // padding after `tag`.
    let source = r#"
type O = struct(ordered) { tag: u8, wide: u32, half: i16, next: u8.&raw };
unsafe extern(struct { lib = "env" }) static inspect: unsafe fn(O.&raw, usize) -> ();
static main = fn () -> usize {
    let mut byte: [u8; 1] = [7];
    let mut o = O(struct { tag = 200, wide = 4000000000, half = -2, next = byte.&raw.cast::<u8>() });
    unsafe { inspect(o.&raw, size_of::<O>()); };
    offset_of::<O, "tag">() * 1000000 + offset_of::<O, "wide">() * 10000
        + offset_of::<O, "half">() * 100 + offset_of::<O, "next">()
};
"#;
    let (offsets, seen) = run(&compile(source), |linker| {
        linker
            .func_wrap(
                "env",
                "inspect",
                |mut caller: wasmi::Caller<'_, Vec<u8>>, at: i32, size: i32| {
                    let mut bytes = vec![0u8; size as usize];
                    memory(&caller)
                        .read(&caller, at as usize, &mut bytes)
                        .expect("inside memory");
                    let next = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
                    let mut pointee = [0u8];
                    memory(&caller)
                        .read(&caller, next as usize, &mut pointee)
                        .expect("`next` points into memory");
                    bytes.push(pointee[0]);
                    caller.data_mut().extend(bytes);
                },
            )
            .expect("inspect");
    });
    assert_eq!(offsets, 40812, "tag 0, wide 4, half 8, next 12");
    assert_eq!(seen.len(), 17, "16 bytes, then the byte `next` points at");
    assert_eq!(seen[0], 200);
    assert_eq!(&seen[4..8], &4_000_000_000u32.to_le_bytes());
    assert_eq!(&seen[8..10], &(-2i16).to_le_bytes());
    assert_eq!(seen[16], 7);
}

#[test]
fn wasi_fd_read_fills_buffers_the_module_reads_back() {
    // The host writes bytes through each iovec and the count through
    // `nread`; the module reads them back at `u8` and `usize` width.
    let source = r#"
type Iovec = struct(ordered) { buf: u8.&raw, buf_len: usize };
unsafe extern(struct { lib = "wasi_snapshot_preview1" }) static fd_read:
    unsafe fn(u32, Iovec.&raw, usize, usize.&raw) -> u16;
static main = fn () -> usize {
    let mut buf: [u8; 4] = [0; 4];
    let p = buf.&raw.cast::<u8>();
    let mut iov: [Iovec; 2] = [
        Iovec(struct { buf = p, buf_len = 2 }),
        Iovec(struct { buf = unsafe { add(p, 2) }, buf_len = 2 }),
    ];
    let mut count: [usize; 1] = [0];
    let errno = unsafe { fd_read(0, iov.&raw.cast::<Iovec>(), 2, count.&raw.cast::<usize>()) };
    if errno != 0 { 0 } else {
        count[0] * 1000000 + buf[0].into::<usize>() * 10000
            + buf[1].into::<usize>() * 100 + buf[2].into::<usize>() + buf[3].into::<usize>()
    }
};
"#;
    let (result, _) = run(&compile(source), |linker| {
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "fd_read",
                |mut caller: wasmi::Caller<'_, Vec<u8>>,
                 fd: i32,
                 iovs: i32,
                 iovs_len: i32,
                 nread: i32|
                 -> i32 {
                    assert_eq!(fd, 0);
                    let memory = memory(&caller);
                    let mut input = b"abc".as_slice();
                    let mut total = 0u32;
                    for i in 0..iovs_len as usize {
                        let mut iovec = [0u8; 8];
                        memory
                            .read(&caller, iovs as usize + 8 * i, &mut iovec)
                            .expect("an iovec inside memory");
                        let buf = u32::from_le_bytes(iovec[..4].try_into().unwrap());
                        let len = u32::from_le_bytes(iovec[4..].try_into().unwrap());
                        let n = input.len().min(len as usize);
                        memory
                            .write(&mut caller, buf as usize, &input[..n])
                            .expect("a buffer inside memory");
                        input = &input[n..];
                        total += n as u32;
                    }
                    memory
                        .write(&mut caller, nread as usize, &total.to_le_bytes())
                        .expect("`nread` inside memory");
                    0
                },
            )
            .expect("fd_read");
    });
    // "abc": 97, 98, 99, and the fourth byte untouched.
    assert_eq!(result, 3_000_000 + 970_000 + 9_800 + 99);
}

#[test]
fn an_ordered_enum_crosses_by_value_as_its_tag() {
    // T25: an `ordered` enum crosses as its declared tag integer, a `u16`
    // here, so the import takes and returns an `i32`.
    let source = r#"
type Errno = enum(ordered, u16) { Success, Badf, Io };
unsafe extern(struct { lib = "env" }) static next: unsafe fn(Errno) -> Errno;
static main = fn () -> usize {
    match unsafe { next(Errno::Badf) } {
        ::Success => 1,
        ::Badf => 2,
        ::Io => 3,
    }
};
"#;
    let (result, _) = run(&compile(source), |linker| {
        linker
            .func_wrap("env", "next", |errno: i32| -> i32 {
                assert_eq!(errno, 1, "`Badf` is tag 1");
                errno + 1
            })
            .expect("next");
    });
    assert_eq!(result, 3);
}
