//! `search.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/search.h.html>.

#![allow(non_camel_case_types)]

use alloc::{boxed::Box, vec::Vec};
use core::ptr;

use crate::{
    header::{errno, string::strcmp},
    platform::{
        ERRNO,
        types::{c_char, c_int, c_void, size_t},
    },
    sync::Mutex,
};

/// An entry of the hsearch table.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct entry {
    pub key: *mut c_char,
    pub data: *mut c_void,
}

/// See [`entry`].
pub type ENTRY = entry;

/// What hsearch does with an absent key.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ACTION {
    FIND,
    ENTER,
}

/// When twalk visits a node.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum VISIT {
    preorder,
    postorder,
    endorder,
    leaf,
}

/// A tsearch tree node: a pointer to one points to the key.
pub type posix_tnode = c_void;

// (These types are declared in cbindgen.toml, as POSIX names them.)

// hcreate, hsearch, hdestroy: one table, open addressing.

struct Table(Vec<ENTRY>, usize);
unsafe impl Send for Table {}

static TABLE: Mutex<Option<Table>> = Mutex::new(None);

fn hash(key: *const c_char) -> usize {
    // FNV-1a
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut p = key.cast::<u8>();
    unsafe {
        while *p != 0 {
            h = (h ^ u64::from(*p)).wrapping_mul(0x0100_0000_01b3);
            p = p.add(1);
        }
    }
    h as usize
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/hcreate.html>.
#[unsafe(no_mangle)]
pub extern "C" fn hcreate(nel: size_t) -> c_int {
    let mut table = TABLE.lock();
    if table.is_some() {
        return 0;
    }
    // At most 3/4 full, a power of two.
    let Some(cap) = nel
        .max(8)
        .checked_mul(4)
        .map(|n| n / 3 + 1)
        .and_then(usize::checked_next_power_of_two)
    else {
        ERRNO.set(errno::ENOMEM);
        return 0;
    };
    let mut entries = Vec::new();
    if entries.try_reserve_exact(cap).is_err() {
        ERRNO.set(errno::ENOMEM);
        return 0;
    }
    entries.resize(
        cap,
        ENTRY {
            key: ptr::null_mut(),
            data: ptr::null_mut(),
        },
    );
    *table = Some(Table(entries, 0));
    1
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/hdestroy.html>.
#[unsafe(no_mangle)]
pub extern "C" fn hdestroy() {
    *TABLE.lock() = None;
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/hsearch.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hsearch(item: ENTRY, action: ACTION) -> *mut ENTRY {
    let mut guard = TABLE.lock();
    let Some(Table(entries, used)) = guard.as_mut() else {
        ERRNO.set(if action == ACTION::ENTER {
            errno::ENOMEM
        } else {
            errno::ESRCH
        });
        return ptr::null_mut();
    };
    let mask = entries.len() - 1;
    let mut i = hash(item.key) & mask;
    loop {
        let slot = &mut entries[i];
        if slot.key.is_null() {
            break;
        }
        if unsafe { strcmp(slot.key, item.key) } == 0 {
            return slot;
        }
        i = (i + 1) & mask;
    }
    if action == ACTION::FIND {
        ERRNO.set(errno::ESRCH);
        return ptr::null_mut();
    }
    // Keep a free slot so that a search always ends.
    if *used + 1 >= entries.len() {
        ERRNO.set(errno::ENOMEM);
        return ptr::null_mut();
    }
    *used += 1;
    entries[i] = item;
    &mut entries[i]
}

// insque, remque

#[repr(C)]
struct Link {
    next: *mut Link,
    prev: *mut Link,
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/insque.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn insque(element: *mut c_void, pred: *mut c_void) {
    let element = element.cast::<Link>();
    let pred = pred.cast::<Link>();
    unsafe {
        if pred.is_null() {
            (*element).next = ptr::null_mut();
            (*element).prev = ptr::null_mut();
            return;
        }
        (*element).next = (*pred).next;
        (*element).prev = pred;
        if !(*pred).next.is_null() {
            (*(*pred).next).prev = element;
        }
        (*pred).next = element;
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/remque.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn remque(element: *mut c_void) {
    let element = element.cast::<Link>();
    unsafe {
        if !(*element).next.is_null() {
            (*(*element).next).prev = (*element).prev;
        }
        if !(*element).prev.is_null() {
            (*(*element).prev).next = (*element).next;
        }
    }
}

// lfind, lsearch

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/lfind.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lfind(
    key: *const c_void,
    base: *const c_void,
    nelp: *mut size_t,
    width: size_t,
    compar: Option<unsafe extern "C" fn(*const c_void, *const c_void) -> c_int>,
) -> *mut c_void {
    let compar = compar.expect("lfind: no comparison function");
    let n = unsafe { *nelp };
    for i in 0..n {
        let item = unsafe { base.cast::<u8>().add(i * width) }.cast::<c_void>();
        if unsafe { compar(key, item) } == 0 {
            return item.cast_mut();
        }
    }
    ptr::null_mut()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/lsearch.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lsearch(
    key: *const c_void,
    base: *mut c_void,
    nelp: *mut size_t,
    width: size_t,
    compar: Option<unsafe extern "C" fn(*const c_void, *const c_void) -> c_int>,
) -> *mut c_void {
    let found = unsafe { lfind(key, base, nelp, width, compar) };
    if !found.is_null() {
        return found;
    }
    unsafe {
        let item = base.cast::<u8>().add(*nelp * width);
        ptr::copy(key.cast::<u8>(), item, width);
        *nelp += 1;
        item.cast()
    }
}

// tsearch, tfind, tdelete, twalk, tdestroy: an AVL tree. Nodes are never
// given another key, so a node pointer stays valid (and its key) until its
// key is deleted.

#[repr(C)]
struct Node {
    // First: a posix_tnode * points to the key.
    key: *const c_void,
    left: *mut Node,
    right: *mut Node,
    height: c_int,
}

fn height(n: *mut Node) -> c_int {
    if n.is_null() {
        0
    } else {
        unsafe { (*n).height }
    }
}

unsafe fn update(n: *mut Node) {
    unsafe { (*n).height = 1 + height((*n).left).max(height((*n).right)) };
}

unsafe fn rotate_right(n: *mut Node) -> *mut Node {
    unsafe {
        let l = (*n).left;
        (*n).left = (*l).right;
        (*l).right = n;
        update(n);
        update(l);
        l
    }
}

unsafe fn rotate_left(n: *mut Node) -> *mut Node {
    unsafe {
        let r = (*n).right;
        (*n).right = (*r).left;
        (*r).left = n;
        update(n);
        update(r);
        r
    }
}

/// Restore the AVL balance of `n` (its subtrees balanced); the new root.
unsafe fn rebalance(n: *mut Node) -> *mut Node {
    unsafe {
        update(n);
        let balance = height((*n).left) - height((*n).right);
        if balance > 1 {
            if height((*(*n).left).left) < height((*(*n).left).right) {
                (*n).left = rotate_left((*n).left);
            }
            rotate_right(n)
        } else if balance < -1 {
            if height((*(*n).right).right) < height((*(*n).right).left) {
                (*n).right = rotate_right((*n).right);
            }
            rotate_left(n)
        } else {
            n
        }
    }
}

/// Insert `key` under `n` unless present; the new subtree root, and the
/// key's node (null if it could not be allocated).
unsafe fn insert(
    n: *mut Node,
    key: *const c_void,
    compar: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
    found: &mut *mut Node,
) -> *mut Node {
    if n.is_null() {
        let node = Box::into_raw(Box::new(Node {
            key,
            left: ptr::null_mut(),
            right: ptr::null_mut(),
            height: 1,
        }));
        *found = node;
        return node;
    }
    unsafe {
        let c = compar(key, (*n).key);
        if c == 0 {
            *found = n;
            return n;
        }
        if c < 0 {
            (*n).left = insert((*n).left, key, compar, found);
        } else {
            (*n).right = insert((*n).right, key, compar, found);
        }
        rebalance(n)
    }
}

/// Detach the leftmost node of `n`; the new subtree root, and that node.
unsafe fn take_min(n: *mut Node, min: &mut *mut Node) -> *mut Node {
    unsafe {
        if (*n).left.is_null() {
            *min = n;
            return (*n).right;
        }
        (*n).left = take_min((*n).left, min);
        rebalance(n)
    }
}

/// Remove `key` from under `n` (whose parent is `parent`); the new subtree
/// root. `deleted_parent` is set to the removed node's parent, if found.
unsafe fn remove(
    n: *mut Node,
    parent: *mut Node,
    key: *const c_void,
    compar: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
    deleted_parent: &mut Option<*mut Node>,
) -> *mut Node {
    if n.is_null() {
        return n;
    }
    unsafe {
        let c = compar(key, (*n).key);
        if c < 0 {
            (*n).left = remove((*n).left, n, key, compar, deleted_parent);
        } else if c > 0 {
            (*n).right = remove((*n).right, n, key, compar, deleted_parent);
        } else {
            *deleted_parent = Some(parent);
            let (left, right) = ((*n).left, (*n).right);
            drop(Box::from_raw(n));
            if left.is_null() {
                return right;
            }
            if right.is_null() {
                return left;
            }
            // The successor node takes the removed one's place.
            let mut min = ptr::null_mut();
            let right = take_min(right, &mut min);
            (*min).left = left;
            (*min).right = right;
            return rebalance(min);
        }
        rebalance(n)
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/tsearch.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tsearch(
    key: *const c_void,
    rootp: *mut *mut posix_tnode,
    compar: Option<unsafe extern "C" fn(*const c_void, *const c_void) -> c_int>,
) -> *mut posix_tnode {
    let (Some(compar), false) = (compar, rootp.is_null()) else {
        return ptr::null_mut();
    };
    let mut found = ptr::null_mut();
    unsafe {
        let root = insert((*rootp).cast(), key, compar, &mut found);
        *rootp = root.cast();
    }
    found.cast()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/tfind.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tfind(
    key: *const c_void,
    rootp: *const *mut posix_tnode,
    compar: Option<unsafe extern "C" fn(*const c_void, *const c_void) -> c_int>,
) -> *mut posix_tnode {
    let (Some(compar), false) = (compar, rootp.is_null()) else {
        return ptr::null_mut();
    };
    let mut n: *mut Node = unsafe { (*rootp).cast() };
    while !n.is_null() {
        let c = unsafe { compar(key, (*n).key) };
        if c == 0 {
            break;
        }
        n = unsafe {
            if c < 0 { (*n).left } else { (*n).right }
        };
    }
    n.cast()
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/tdelete.html>.
///
/// Returns the deleted node's parent, or for the root `rootp` (an
/// unspecified non-null pointer).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tdelete(
    key: *const c_void,
    rootp: *mut *mut posix_tnode,
    compar: Option<unsafe extern "C" fn(*const c_void, *const c_void) -> c_int>,
) -> *mut c_void {
    let (Some(compar), false) = (compar, rootp.is_null()) else {
        return ptr::null_mut();
    };
    let mut deleted_parent = None;
    unsafe {
        let root = remove(
            (*rootp).cast(),
            ptr::null_mut(),
            key,
            compar,
            &mut deleted_parent,
        );
        *rootp = root.cast();
    }
    match deleted_parent {
        None => ptr::null_mut(),
        Some(parent) if parent.is_null() => rootp.cast(),
        Some(parent) => parent.cast(),
    }
}

unsafe fn walk(
    n: *const Node,
    action: unsafe extern "C" fn(*const posix_tnode, VISIT, c_int),
    depth: c_int,
) {
    unsafe {
        if (*n).left.is_null() && (*n).right.is_null() {
            action(n.cast(), VISIT::leaf, depth);
            return;
        }
        action(n.cast(), VISIT::preorder, depth);
        if !(*n).left.is_null() {
            walk((*n).left, action, depth + 1);
        }
        action(n.cast(), VISIT::postorder, depth);
        if !(*n).right.is_null() {
            walk((*n).right, action, depth + 1);
        }
        action(n.cast(), VISIT::endorder, depth);
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/twalk.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn twalk(
    root: *const posix_tnode,
    action: Option<unsafe extern "C" fn(*const posix_tnode, VISIT, c_int)>,
) {
    if let (Some(action), false) = (action, root.is_null()) {
        unsafe { walk(root.cast(), action, 0) };
    }
}

/// GNU: free a whole tree, calling `free_node` on each key.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tdestroy(
    root: *mut posix_tnode,
    free_node: Option<unsafe extern "C" fn(*mut c_void)>,
) {
    let n = root.cast::<Node>();
    if n.is_null() {
        return;
    }
    unsafe {
        tdestroy((*n).left.cast(), free_node);
        tdestroy((*n).right.cast(), free_node);
        let node = Box::from_raw(n);
        if let Some(free_node) = free_node {
            free_node(node.key.cast_mut());
        }
    }
}
