# labby-js-heap — Code Mode's memory limit

This crate is a sanctioned unsafe boundary: `rquickjs`'s `Allocator` is an unsafe trait. It holds the limit on what QuickJS may allocate for one Code Mode run and nothing else.

Keep it to delegation and counting. Every pointer comes from and goes back to `RustAllocator`; never do pointer arithmetic here. Refuse by returning null, never by panicking: these functions are called from C.

Count what the engine requests from the allocator, not live JavaScript blocks. QuickJS keeps small blocks in 4 KiB arenas, and its own `set_memory_limit` misses the unused part of each one.
