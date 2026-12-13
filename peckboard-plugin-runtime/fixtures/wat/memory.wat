;; Two memories: $mem (1 page, exported, used by the canonical ABI) and $big
;; (1984 pages = 124 MiB). Together they fit a 128 MiB budget; `handle`
;; then grows $mem by 64 pages (4 MiB), which the budget must refuse, and
;; returns the error "grow failed". Under a smaller budget the component
;; does not instantiate.
(component
  (core module $m
    (memory $mem (export "memory") 1)
    (memory $big 1984)
    (global $bump (mut i32) (i32.const 4096))
    (data (memory $mem) (i32.const 64) "grow failed")
    (func (export "realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      (local.set $p
        (i32.and (i32.add (global.get $bump) (i32.const 7)) (i32.const -8)))
      (global.set $bump (i32.add (local.get $p) (local.get 3)))
      (local.get $p))
    (func (export "setup") (result i32)
      (i32.store8 (i32.const 0) (i32.const 0))
      (i32.const 0))
    (func (export "handle") (param i32 i32 i32 i32) (result i32)
      (if (i32.eq (memory.grow $mem (i32.const 64)) (i32.const -1))
        (then
          (i32.store8 (i32.const 16) (i32.const 1))
          (i32.store (i32.const 20) (i32.const 64))
          (i32.store (i32.const 24) (i32.const 11)))
        (else
          (i32.store8 (i32.const 16) (i32.const 0))
          (i32.store (i32.const 20) (i32.const 64))
          (i32.store (i32.const 24) (i32.const 0))))
      (i32.const 16))
    (func (export "shutdown"))
  )
  (core instance $i (instantiate $m))
  (func (export "setup") (result (result (error string)))
    (canon lift (core func $i "setup") (memory (core memory $i "memory"))))
  (func (export "handle")
    (param "hook" string) (param "payload" string)
    (result (result string (error string)))
    (canon lift (core func $i "handle") (memory (core memory $i "memory"))
      (realloc (core func $i "realloc"))))
  (func (export "shutdown")
    (canon lift (core func $i "shutdown")))
)
