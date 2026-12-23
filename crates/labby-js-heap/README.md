# labby-js-heap

`labby-js-heap` limits the memory QuickJS may hold for one Code Mode run. It is a
sanctioned unsafe boundary, like [`labby-winjob`](../labby-winjob): `rquickjs`'s
`Allocator` is an unsafe trait, and the rest of the workspace forbids unsafe code.

`CappedHeap::new(limit)` returns the allocator to build a runtime with, and a
`HeapStatus` that says whether the limit was ever reached. The allocator passes
every request to `rquickjs`'s `RustAllocator` and counts the bytes it hands out.
A request over the limit gets a null pointer, which the engine reports as out of
memory.

QuickJS has a limit of its own, but it counts live blocks. Since `rquickjs` 0.15
small blocks live in 4 KiB arenas, and a script that keeps one block in each can
hold ten times that limit. This crate counts the arenas.

[`labby-codemode`](../labby-codemode) sets the limit. The crate has no features
and works the same on every platform.
