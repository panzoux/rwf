//! Run-time binding to C/Migemo's shared library — `migemo.dll` on Windows,
//! `libmigemo.so.1` on Linux, `libmigemo.dylib` on macOS (plan/8.10).
//!
//! The library is loaded with `libloading`, so rwf builds and runs without it;
//! rwf-lib falls back to the built-in `rustmigemo` when it is missing. C/Migemo
//! reads its text dictionary (`migemo-dict`) and the conversion tables next to it
//! (`roma2hira.dat`, `hira2kata.dat`, `han2zen.dat`, `zen2han.dat`) directly, so
//! nothing is converted at start-up.
//!
//! All `unsafe` code of the C/Migemo integration lives in this crate; every block
//! carries a `// SAFETY:` comment.
#![allow(unsafe_code)] // FFI to C/Migemo; see the crate docs.

use std::ffi::{c_char, c_int, c_uchar, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

/// File name of the library on this platform, for building search locations.
#[cfg(windows)]
pub const LIBRARY_FILE_NAME: &str = "migemo.dll";
/// File name of the library on this platform, for building search locations.
#[cfg(target_os = "macos")]
pub const LIBRARY_FILE_NAME: &str = "libmigemo.dylib";
/// File name of the library on this platform, for building search locations.
#[cfg(all(unix, not(target_os = "macos")))]
pub const LIBRARY_FILE_NAME: &str = "libmigemo.so.1";

/// Errors from loading C/Migemo or querying it.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot load {}: {reason}", path.display())]
    Load { path: PathBuf, reason: String },
    #[error("{} is not a usable C/Migemo library: {reason}", path.display())]
    Unsupported { path: PathBuf, reason: String },
    #[error("C/Migemo cannot use the dictionary {}: {reason}", path.display())]
    Dictionary { path: PathBuf, reason: String },
    #[error("C/Migemo query failed: {0}")]
    Query(String),
}

// The C functions are `__stdcall` on 32-bit Windows (MIGEMO_CALLTYPE in migemo.h)
// and the platform C convention everywhere else, which is what "system" means.
type OpenFn = unsafe extern "system" fn(dict: *const c_char) -> *mut c_void;
type CloseFn = unsafe extern "system" fn(object: *mut c_void);
type QueryFn =
    unsafe extern "system" fn(object: *mut c_void, query: *const c_uchar) -> *mut c_uchar;
type ReleaseFn = unsafe extern "system" fn(object: *mut c_void, string: *mut c_uchar);
type SetOperatorFn =
    unsafe extern "system" fn(object: *mut c_void, index: c_int, op: *const c_uchar) -> c_int;
type GetOperatorFn = unsafe extern "system" fn(object: *mut c_void, index: c_int) -> *const c_uchar;
type IsEnableFn = unsafe extern "system" fn(object: *mut c_void) -> c_int;
type SetEscapeCharsFn = unsafe extern "system" fn(object: *mut c_void, chars: *const c_uchar);

/// Characters C/Migemo is told to backslash-escape in its output, when the
/// library has `migemo_set_escape_chars` (C/Migemo 1.8.0 and later).
///
/// Its default (`\.*+^$/`) leaves `?|()[]{}` bare, so a query such as `c++` or
/// `(a|b)` produced an invalid or wrong pattern. Every character here may be
/// escaped both inside and outside a class in Rust's `regex`; `-` is listed so a
/// class C/Migemo builds never forms a range by accident.
pub const ESCAPE_CHARS: &str = r"\.*+?^$|()[]{}-/";

/// `MIGEMO_OPINDEX_*` from migemo.h, with the text Rust's `regex` crate needs.
///
/// C/Migemo's defaults are a capturing `(`…`)` group and `\s*` between every
/// character (for matching across line breaks); file names have no line breaks,
/// so the newline operator is empty.
const OPERATORS: [(c_int, &[u8]); 6] = [
    (0, b"|\0"),   // OR
    (1, b"(?:\0"), // NEST_IN
    (2, b")\0"),   // NEST_OUT
    (3, b"[\0"),   // SELECT_IN
    (4, b"]\0"),   // SELECT_OUT
    (5, b"\0"),    // NEWLINE
];

#[derive(Clone, Copy)]
struct Fns {
    open: OpenFn,
    close: CloseFn,
    query: QueryFn,
    release: ReleaseFn,
    set_operator: SetOperatorFn,
    get_operator: GetOperatorFn,
    is_enable: IsEnableFn,
    /// Missing before C/Migemo 1.8.0.
    set_escape_chars: Option<SetEscapeCharsFn>,
}

/// An open C/Migemo object with its dictionary loaded.
pub struct Migemo {
    handle: NonNull<c_void>,
    fns: Fns,
    library_path: PathBuf,
    dictionary_path: PathBuf,
    escapes_metacharacters: bool,
    // Dropped after `handle` is closed (see Drop), so the code stays mapped.
    _lib: libloading::Library,
}

// SAFETY: `Migemo` owns its C/Migemo object exclusively and C/Migemo keeps no
// thread-local state, so moving it to another thread is fine. It is deliberately
// not `Sync`: `migemo_query` reuses buffers inside the object.
unsafe impl Send for Migemo {}

impl std::fmt::Debug for Migemo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Migemo")
            .field("library_path", &self.library_path)
            .field("dictionary_path", &self.dictionary_path)
            .finish()
    }
}

impl Migemo {
    /// Load the library at `library` and open the text dictionary `dictionary`
    /// (`migemo-dict`; the `.dat` tables are read from the same directory).
    pub fn open(library: &Path, dictionary: &Path) -> Result<Self, Error> {
        let load_err = |reason: String| Error::Load {
            path: library.to_path_buf(),
            reason,
        };
        let dict_err = |reason: &str| Error::Dictionary {
            path: dictionary.to_path_buf(),
            reason: reason.into(),
        };
        let dict_c = path_to_cstring(dictionary).ok_or_else(|| {
            dict_err("the path cannot be passed to C/Migemo (on Windows it must be ASCII)")
        })?;

        // SAFETY: loading runs the library's initialisers, which C/Migemo does not
        // have; the path is the user's configuration or a fixed install location.
        let lib =
            unsafe { libloading::Library::new(library) }.map_err(|e| load_err(e.to_string()))?;

        let fns = Fns {
            open: symbol(&lib, library, b"migemo_open\0")?,
            close: symbol(&lib, library, b"migemo_close\0")?,
            query: symbol(&lib, library, b"migemo_query\0")?,
            release: symbol(&lib, library, b"migemo_release\0")?,
            set_operator: symbol(&lib, library, b"migemo_set_operator\0")?,
            get_operator: symbol(&lib, library, b"migemo_get_operator\0")?,
            is_enable: symbol(&lib, library, b"migemo_is_enable\0")?,
            set_escape_chars: symbol(&lib, library, b"migemo_set_escape_chars\0").ok(),
        };

        // SAFETY: `dict_c` is a valid NUL-terminated string that outlives the call.
        let raw = unsafe { (fns.open)(dict_c.as_ptr()) };
        let handle = NonNull::new(raw).ok_or_else(|| dict_err("migemo_open returned NULL"))?;
        let migemo = Self {
            handle,
            fns,
            library_path: library.to_path_buf(),
            dictionary_path: dictionary.to_path_buf(),
            escapes_metacharacters: fns.set_escape_chars.is_some(),
            _lib: lib,
        };
        // From here on, an early return drops `migemo`, which closes the handle.

        // SAFETY: `handle` is the live object returned by migemo_open.
        if unsafe { (fns.is_enable)(handle.as_ptr()) } == 0 {
            return Err(dict_err("the dictionary did not load"));
        }
        for (index, op) in OPERATORS {
            // SAFETY: live handle; `op` is NUL-terminated and C/Migemo copies it.
            unsafe { (fns.set_operator)(handle.as_ptr(), index, op.as_ptr()) };
            // Read it back rather than trusting the return value, whose meaning
            // differs between C/Migemo versions.
            // SAFETY: live handle; the returned string is owned by the object and
            // is copied before the next call into C/Migemo.
            let now = unsafe {
                let p = (fns.get_operator)(handle.as_ptr(), index);
                (!p.is_null()).then(|| CStr::from_ptr(p.cast::<c_char>()).to_bytes().to_vec())
            };
            if now.as_deref() != Some(&op[..op.len() - 1]) {
                return Err(Error::Unsupported {
                    path: library.to_path_buf(),
                    reason: format!("migemo_set_operator({index}) did not take effect"),
                });
            }
        }
        if let Some(set_escape_chars) = fns.set_escape_chars {
            let chars = CString::new(ESCAPE_CHARS).map_err(|_| Error::Unsupported {
                path: library.to_path_buf(),
                reason: "escape characters contain NUL".into(),
            })?;
            // SAFETY: live handle; `chars` is NUL-terminated ASCII that outlives
            // the call, and C/Migemo copies it into a bitmap.
            unsafe { set_escape_chars(handle.as_ptr(), chars.as_ptr().cast::<c_uchar>()) };
        }
        Ok(migemo)
    }

    /// The regular expression C/Migemo builds for `query`, in the dictionary's
    /// encoding — an error unless that is UTF-8.
    pub fn query(&self, query: &str) -> Result<String, Error> {
        let q = CString::new(query).map_err(|_| Error::Query("query contains NUL".into()))?;
        // SAFETY: live handle; `q` is NUL-terminated and outlives the call. The
        // result is copied, then handed back to migemo_release exactly once.
        let bytes = unsafe {
            let p = (self.fns.query)(self.handle.as_ptr(), q.as_ptr().cast::<c_uchar>());
            if p.is_null() {
                return Err(Error::Query("migemo_query returned NULL".into()));
            }
            let bytes = CStr::from_ptr(p.cast::<c_char>()).to_bytes().to_vec();
            (self.fns.release)(self.handle.as_ptr(), p);
            bytes
        };
        String::from_utf8(bytes)
            .map_err(|_| Error::Query("the result is not UTF-8 (is the dictionary UTF-8?)".into()))
    }

    /// Whether the library escapes every character of [`ESCAPE_CHARS`] in its
    /// output (it has `migemo_set_escape_chars`). Without it, a query holding
    /// regex metacharacters can produce an invalid or wrong pattern.
    pub fn escapes_metacharacters(&self) -> bool {
        self.escapes_metacharacters
    }

    /// The library this object was loaded from.
    pub fn library_path(&self) -> &Path {
        &self.library_path
    }

    /// The dictionary this object was opened with.
    pub fn dictionary_path(&self) -> &Path {
        &self.dictionary_path
    }
}

impl Drop for Migemo {
    fn drop(&mut self) {
        // SAFETY: the handle came from migemo_open and is closed exactly once,
        // while the library is still loaded (`_lib` drops after this).
        unsafe { (self.fns.close)(self.handle.as_ptr()) };
    }
}

/// Copy the exported function `name` (NUL-terminated) out of `lib` as a `T`.
///
/// Only called with the function types declared above, which match C/Migemo's
/// migemo.h; callers keep `lib` loaded for as long as they use the pointer.
fn symbol<T: Copy>(lib: &libloading::Library, library: &Path, name: &[u8]) -> Result<T, Error> {
    // SAFETY: `T` is one of the fn-pointer types above, matching the C declaration
    // of `name`; the caller keeps `lib` loaded while it uses the copied pointer.
    unsafe { lib.get::<T>(name) }
        .map(|s| *s)
        .map_err(|e| Error::Unsupported {
            path: library.to_path_buf(),
            reason: format!(
                "{} is not exported: {e}",
                String::from_utf8_lossy(name.strip_suffix(b"\0").unwrap_or(name))
            ),
        })
}

/// `path` as the `char*` C/Migemo's `fopen` expects. Windows interprets it in the
/// ANSI code page, so only ASCII paths are passed there.
fn path_to_cstring(path: &Path) -> Option<CString> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        CString::new(path.as_os_str().as_bytes()).ok()
    }
    #[cfg(not(unix))]
    {
        let s = path.to_str().filter(|s| s.is_ascii())?;
        CString::new(s).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_library_is_a_load_error() {
        let dir = tempfile::tempdir().unwrap();
        let dict = dir.path().join("migemo-dict");
        std::fs::write(&dict, "にほん\t日本\n").unwrap();
        let err = Migemo::open(&dir.path().join(LIBRARY_FILE_NAME), &dict).unwrap_err();
        assert!(matches!(err, Error::Load { .. }), "{err}");
    }

    #[cfg(not(unix))]
    #[test]
    fn non_ascii_dictionary_path_is_refused_before_loading() {
        let err =
            Migemo::open(Path::new("missing.dll"), Path::new("C:\\辞書\\migemo-dict")).unwrap_err();
        assert!(matches!(err, Error::Dictionary { .. }), "{err}");
    }
}
