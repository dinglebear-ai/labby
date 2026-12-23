//! The memory limit of one Code Mode engine.

#![deny(unsafe_op_in_unsafe_fn)]

use std::cell::Cell;
use std::ptr;
use std::rc::Rc;

use rquickjs::allocator::{Allocator, RustAllocator};

/// An engine allocator that refuses to hold more than `limit` bytes.
pub struct CappedHeap {
    held: usize,
    limit: usize,
    ran_out: Rc<Cell<bool>>,
}

/// What became of a [`CappedHeap`] that now belongs to an engine.
pub struct HeapStatus(Rc<Cell<bool>>);

impl HeapStatus {
    /// Whether the engine was ever refused memory.
    pub fn ran_out(&self) -> bool {
        self.0.get()
    }
}

impl CappedHeap {
    pub fn new(limit: usize) -> (Self, HeapStatus) {
        let ran_out = Rc::new(Cell::new(false));
        let status = HeapStatus(Rc::clone(&ran_out));
        let heap = Self {
            held: 0,
            limit,
            ran_out,
        };
        (heap, status)
    }

    /// Whether `size` more bytes fit once `released` bytes are given back.
    fn admits(&self, size: usize, released: usize) -> bool {
        (self.held - released)
            .checked_add(size)
            .is_some_and(|held| held <= self.limit)
    }

    fn refuse(&self) -> *mut u8 {
        self.ran_out.set(true);
        ptr::null_mut()
    }

    /// Count a block that replaces one of `released` bytes.
    fn keep(&mut self, block: *mut u8, released: usize) -> *mut u8 {
        if block.is_null() {
            return self.refuse();
        }
        // SAFETY: `block` is not null and `RustAllocator` just returned it.
        let size = unsafe { RustAllocator::usable_size(block) };
        self.held = self.held - released + size;
        block
    }
}

// SAFETY: every block comes from `RustAllocator` with its size and alignment
// unchanged, and goes back to it. A refusal is a null pointer, which the trait
// allows.
unsafe impl Allocator for CappedHeap {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        if !self.admits(size, 0) {
            return self.refuse();
        }
        let block = RustAllocator.alloc(size);
        self.keep(block, 0)
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        // `RustAllocator` panics when the product overflows.
        let Some(total) = count.checked_mul(size) else {
            return self.refuse();
        };
        if total == 0 {
            // Its answer to an empty request, which is not a refusal.
            return ptr::null_mut();
        }
        if !self.admits(total, 0) {
            return self.refuse();
        }
        let block = RustAllocator.calloc(count, size);
        self.keep(block, 0)
    }

    unsafe fn dealloc(&mut self, block: *mut u8) {
        // SAFETY: the caller passes a block this allocator returned, so
        // `RustAllocator` returned it.
        unsafe {
            self.held -= RustAllocator::usable_size(block);
            RustAllocator.dealloc(block);
        }
    }

    unsafe fn realloc(&mut self, block: *mut u8, size: usize) -> *mut u8 {
        if block.is_null() {
            return self.alloc(size);
        }
        // SAFETY: as in `dealloc`. On failure `RustAllocator` leaves the old
        // block in place, and it stays counted.
        unsafe {
            let released = RustAllocator::usable_size(block);
            if !self.admits(size, released) {
                return self.refuse();
            }
            let moved = RustAllocator.realloc(block, size);
            self.keep(moved, released)
        }
    }

    unsafe fn usable_size(block: *mut u8) -> usize {
        // SAFETY: as in `dealloc`.
        unsafe { RustAllocator::usable_size(block) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_counted_until_they_are_given_back() {
        let (mut heap, status) = CappedHeap::new(1024);
        let first = heap.alloc(512);
        let second = heap.calloc(2, 200);
        assert_eq!(heap.held, 912);
        // SAFETY: both blocks came from `heap` and are used once more each.
        unsafe {
            let second = heap.realloc(second, 512);
            assert_eq!(heap.held, 1024);
            assert!(!status.ran_out());
            heap.dealloc(first);
            heap.dealloc(second);
        }
        assert_eq!(heap.held, 0);
    }

    #[test]
    fn a_request_over_the_limit_is_refused_and_remembered() {
        type Request = fn(&mut CappedHeap) -> *mut u8;
        let requests: [Request; 4] = [
            |heap| heap.alloc(513),
            |heap| heap.alloc(usize::MAX),
            |heap| heap.calloc(2, 257),
            |heap| heap.calloc(usize::MAX, 2),
        ];
        for request in requests {
            let (mut heap, status) = CappedHeap::new(1024);
            let block = heap.alloc(512);
            assert!(!status.ran_out());
            assert!(request(&mut heap).is_null());
            assert!(status.ran_out());
            assert_eq!(heap.held, 512);
            // SAFETY: `block` came from `heap`.
            unsafe { heap.dealloc(block) };
        }
    }

    #[test]
    fn a_block_that_cannot_grow_stays_valid_and_counted() {
        let (mut heap, status) = CappedHeap::new(1024);
        let block = heap.alloc(1024);
        // SAFETY: `block` came from `heap`, holds 1024 bytes, and a refused
        // `realloc` leaves it in place.
        unsafe {
            block.write_bytes(7, 1024);
            assert!(heap.realloc(block, 1032).is_null());
            assert!(status.ran_out());
            assert_eq!(block.add(1023).read(), 7);
            assert_eq!(heap.held, 1024);
            heap.dealloc(block);
        }
        assert_eq!(heap.held, 0);
    }
}
