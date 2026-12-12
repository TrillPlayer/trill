//! Linked only into the instrumented test executable by scripts/fuzz.py.
use std::ffi::{CString, c_char, c_int};

type Callback = unsafe extern "C" fn(*const u8, usize) -> c_int;
unsafe extern "C" {
    fn LLVMFuzzerRunDriver(argc: *mut c_int, argv: *mut *mut *mut c_char, test: Callback) -> c_int;
}

unsafe extern "C" fn callback(data: *const u8, size: usize) -> c_int {
    // libFuzzer guarantees a readable buffer for this call. Never retain it.
    let input = if size == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data, size) }
    };
    crate::exercise(input);
    0
}

#[test]
#[ignore = "run via scripts/fuzz.py"]
fn run() {
    let args: Vec<_> = std::iter::once("trill-fuzz".to_owned())
        .chain(
            std::env::var("TRILL_FUZZ_ARGS")
                .unwrap()
                .split('\n')
                .map(str::to_owned),
        )
        .map(|s| CString::new(s).unwrap())
        .collect();
    let mut argv: Vec<_> = args.iter().map(|arg| arg.as_ptr().cast_mut()).collect();
    let mut argc = argv.len() as c_int;
    argv.push(std::ptr::null_mut());
    // The driver runs synchronously and only rearranges the argument pointers.
    let result = unsafe { LLVMFuzzerRunDriver(&mut argc, &mut argv.as_mut_ptr(), callback) };
    assert_eq!(result, 0);
}
