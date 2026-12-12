# Faleth control flow — switch, for, break, continue

## `switch`
```flint
switch x {
  case 0      { ... }        // equality
  case 1..=3  { ... }        // inclusive range
  case 4..5   { ... }        // exclusive range
  default     { ... }
}
```
Arms are tested in source order; the first match runs and control flows to after
the switch (no fall-through, no implicit break needed). A `return` inside an arm
returns from the function. Ranges lower to two `icmp` + `band`.

## `for`
```flint
for i in 0..10  { ... }   // exclusive: i = 0..9
for i in 1..=10 { ... }   // inclusive: i = 1..10
```
Desugars to a counter local + head/body/step/exit loop. The bound is evaluated
once (loop-invariant).

## `break` / `continue`
Valid inside `for` and `while`. `break` jumps to the loop exit, `continue` to the
next iteration. Both run the **pending defers of the scopes they unwind** (LIFO)
before jumping — so a `defer` in a loop body still fires when you `continue`
(verified: `continue` on i==3 with `defer n += 1` over 1..=5 yields n==4).

## Unreachable-code handling
The backend tracks whether the current block already ended (returned, jumped via
break/continue, or is a sealed dead block). It uses that to avoid appending to a
terminated block, which is what makes `return`/`break`/`continue` inside `if`
arms compose correctly.
