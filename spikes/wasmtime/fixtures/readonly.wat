;; Hand-authored Component Model fixture matching wit/world.wit, no guest toolchain.
;; Only a single WIT import is available. All core imports are explicitly wired.
(component
  (type $fixture-type (instance
    (type $read (func (param "key" u32) (result u32)))
    (export "read" (func (type $read)))))
  (import "demi:spike/fixture@0.1.0" (instance $fixture (type $fixture-type)))
  (alias export $fixture "read" (func $read))
  (core func $lower (canon lower (func $read)))
  (core module $guest
    (import "host" "read" (func $host_read (param i32) (result i32)))
    (memory 1 2)
    (func (export "run") (param i32) (result i32)
      (local.get 0)
      (call $host_read)))
  (core instance $host (export "read" (func $lower)))
  (core instance $guest-instance (instantiate $guest (with "host" (instance $host))))
  (alias core export $guest-instance "run" (core func $run))
  (type $run-type (func (param "key" u32) (result u32)))
  (func (export "run") (type $run-type) (canon lift (core func $run)))
)
