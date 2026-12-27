use crate::platform::types::{c_int, c_void};
use alloc::vec::Vec;
use core::cell::RefCell;
use spin::Mutex;

#[derive(Clone, Copy)]
struct CxaAtExitFunc {
    func: extern "C" fn(*mut c_void),
    arg: usize,
    dso: usize,
}

#[derive(Clone, Copy)]
struct CxaThreadAtExitFunc {
    func: extern "C" fn(*mut c_void),
    obj: *mut c_void,
    dso: *mut c_void,
}

static CXA_ATEXIT_FUNCS: Mutex<Vec<Option<CxaAtExitFunc>>> = Mutex::new(Vec::new());
#[thread_local]
static DTORS: RefCell<Vec<CxaThreadAtExitFunc>> = RefCell::new(Vec::new());

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __cxa_atexit(
    func: Option<extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    dso: *mut c_void,
) -> c_int {
    let Some(func) = func else {
        return 0;
    };

    let entry = CxaAtExitFunc {
        func,
        arg: arg as usize,
        dso: dso as usize,
    };

    let mut funcs = CXA_ATEXIT_FUNCS.lock();

    for slot in funcs.iter_mut() {
        if slot.is_none() {
            *slot = Some(entry);
            return 0;
        }
    }

    // No empty slots
    funcs.push(Some(entry));
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __cxa_finalize(dso: *mut c_void) {
    let mut funcs = CXA_ATEXIT_FUNCS.lock();

    let dso_usize = dso as usize;

    for slot in funcs.iter_mut().rev() {
        if let Some(entry) = slot.as_ref()
            && (dso.is_null() || entry.dso == dso_usize)
            && let Some(entry_to_run) = slot.take()
        {
            (entry_to_run.func)(entry_to_run.arg as *mut c_void);
        }
    }

    // clean up remaining list
    if dso.is_null() {
        funcs.clear();
    } else {
        funcs.retain(Option::is_some);
    }
}

/// Runs and forgets the `__cxa_atexit` handlers registered by, or living in,
/// the library mapped at `range`, which `dlclose` is about to unmap.
pub(crate) unsafe fn finalize_range(range: core::ops::Range<usize>) {
    let run: Vec<CxaAtExitFunc> = {
        let mut funcs = CXA_ATEXIT_FUNCS.lock();
        let run = funcs
            .iter_mut()
            .rev()
            .filter(|slot| {
                slot.is_some_and(|e| range.contains(&e.dso) || range.contains(&(e.func as usize)))
            })
            .filter_map(Option::take)
            .collect();
        funcs.retain(Option::is_some);
        run
    };
    // Handlers may register others: never hold the lock while running one.
    for entry in run {
        (entry.func)(entry.arg as *mut c_void);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __cxa_thread_atexit_impl(
    func: extern "C" fn(*mut c_void),
    obj: *mut c_void,
    dso: *mut c_void,
) {
    let entry = CxaThreadAtExitFunc { func, obj, dso };
    DTORS.borrow_mut().push(entry);
}

// called internally
pub unsafe fn __cxa_thread_finalize() {
    // Destructors may register further thread-local destructors, so never
    // hold the borrow while running one.
    loop {
        let Some(entry) = DTORS.borrow_mut().pop() else {
            break;
        };
        (entry.func)(entry.obj);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _ITM_deregisterTMCloneTable(_ptr: *mut c_void) {
    // No-op
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn _ITM_registerTMCloneTable(_ptr: *mut c_void, _len: usize) {
    // No-op
}
