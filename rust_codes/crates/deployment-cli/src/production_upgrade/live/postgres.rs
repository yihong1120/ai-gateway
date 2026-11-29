//! Use the installed libpq to translate URI or keyword DSNs to pg_dump's environment.
//! No database connection is opened, and credentials never enter a command argument.
use anyhow::{Result, anyhow, ensure};
use libloading::{Library, Symbol};
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char, c_int, c_void},
    ptr,
};

#[repr(C)]
struct OptionRow {
    keyword: *const c_char,
    envvar: *const c_char,
    compiled: *const c_char,
    val: *const c_char,
    label: *const c_char,
    dispchar: *const c_char,
    dispsize: c_int,
}

struct Rows<'a> {
    pointer: *mut OptionRow,
    free: &'a unsafe extern "C" fn(*mut OptionRow),
}
impl Drop for Rows<'_> {
    fn drop(&mut self) {
        unsafe { (self.free)(self.pointer) }
    }
}
fn values(
    rows: &Rows<'_>,
    value: impl Fn(&OptionRow) -> *const c_char,
) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    let mut p = rows.pointer;
    // libpq terminates each option array with a null keyword; it owns all strings until free.
    while !unsafe { (*p).keyword.is_null() } {
        let row = unsafe { &*p };
        let v = value(row);
        if !v.is_null() {
            map.insert(
                unsafe { CStr::from_ptr(row.keyword) }.to_str()?.to_owned(),
                unsafe { CStr::from_ptr(v) }.to_str()?.to_owned(),
            );
        }
        p = unsafe { p.add(1) };
    }
    Ok(map)
}
pub(super) fn environment(dsn: &str) -> Result<BTreeMap<String, String>> {
    let dsn = CString::new(dsn).map_err(|_| anyhow!("invalid PostgreSQL connection settings"))?;
    // These four stable libpq symbols only allocate/free local option lists.
    unsafe {
        let lib = Library::new("libpq.so.5")?;
        let parse: Symbol<unsafe extern "C" fn(*const c_char, *mut *mut c_char) -> *mut OptionRow> =
            lib.get(b"PQconninfoParse\0")?;
        let defaults: Symbol<unsafe extern "C" fn() -> *mut OptionRow> =
            lib.get(b"PQconndefaults\0")?;
        let free: Symbol<unsafe extern "C" fn(*mut OptionRow)> = lib.get(b"PQconninfoFree\0")?;
        let free_err: Symbol<unsafe extern "C" fn(*mut c_void)> = lib.get(b"PQfreemem\0")?;
        let mut error = ptr::null_mut();
        let parsed = parse(dsn.as_ptr(), &mut error);
        if !error.is_null() {
            free_err(error.cast());
        }
        ensure!(!parsed.is_null(), "invalid PostgreSQL connection settings");
        let parsed = Rows {
            pointer: parsed,
            free: &free,
        };
        let default_options = defaults();
        ensure!(!default_options.is_null(), "could not read libpq defaults");
        let defaults = Rows {
            pointer: default_options,
            free: &free,
        };
        let names = values(&defaults, |r| r.envvar)?;
        values(&parsed, |r| r.val)?
            .into_iter()
            .map(|(k, v)| {
                Ok((
                    names
                        .get(&k)
                        .ok_or_else(|| anyhow!("unsupported PostgreSQL dump option"))?
                        .clone(),
                    v,
                ))
            })
            .collect()
    }
}
