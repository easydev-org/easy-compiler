#!/usr/bin/env bash
# Apply ALL no_std patches to vendored cranelift. Idempotent. Run from project root.
set -e
V=vendor
CK="import json,sys; p=sys.argv[1]; d=json.load(open(p)); d['files']={}; json.dump(d,open(p,'w'))"

clearck() { python3 -c "$CK" "$V/$1/.cargo-checksum.json"; }

# 1. cranelift-control: drop fuzz default (arbitrary/std)
sed -i 's/default = \["fuzz"\]/default = []/' $V/cranelift-control/Cargo.toml

# 2. codegen-shared: no_std + no env!
grep -q '#!\[no_std\]' $V/cranelift-codegen-shared/src/lib.rs || sed -i 's/#!\[deny(missing_docs)\]/#![deny(missing_docs)]\n#![no_std]/' $V/cranelift-codegen-shared/src/lib.rs
sed -i 's/pub const VERSION: &str = env!("CARGO_PKG_VERSION");/pub const VERSION: \&str = "easyos-nostd";/' $V/cranelift-codegen-shared/src/lib.rs
clearck cranelift-codegen-shared

# 3. regalloc2 default no std
sed -i 's/default = \["std"\]/default = []/' $V/regalloc2/Cargo.toml
clearck regalloc2

# 4. cranelift-codegen Cargo.toml: regalloc2/rustc-hash no-default, hashbrown ahash, libm table
CG=$V/cranelift-codegen/Cargo.toml
python3 - "$CG" <<'PY'
import sys
p=sys.argv[1]; s=open(p).read()
s=s.replace('[dependencies.regalloc2]\nversion = "0.11.1"\nfeatures = ["checker"]',
            '[dependencies.regalloc2]\nversion = "0.11.1"\ndefault-features = false\nfeatures = ["checker"]')
s=s.replace('[dependencies.rustc-hash]\nversion = "2.0.0"',
            '[dependencies.rustc-hash]\nversion = "2.0.0"\ndefault-features = false')
# hashbrown stays raw-only (hasher handled via lib.rs Fx alias)
if '[dependencies.libm]' not in s:
    s += '\n[dependencies.libm]\nversion = "0.2"\ndefault-features = false\n'
open(p,'w').write(s)
PY

# 5. bulk std->core/alloc across cranelift-codegen sources
find $V/cranelift-codegen/src -name '*.rs' | while read f; do
  sed -i -E \
    -e 's/\bstd::fmt\b/core::fmt/g' -e 's/\bstd::string\b/alloc::string/g' \
    -e 's/\bstd::vec\b/alloc::vec/g' -e 's/\bstd::boxed\b/alloc::boxed/g' \
    -e 's/\bstd::borrow\b/alloc::borrow/g' -e 's/\bstd::error\b/core::error/g' \
    -e 's/\bstd::mem\b/core::mem/g' -e 's/\bstd::cmp\b/core::cmp/g' \
    -e 's/\bstd::ops\b/core::ops/g' -e 's/\bstd::convert\b/core::convert/g' \
    -e 's/\bstd::iter\b/core::iter/g' -e 's/\bstd::default\b/core::default/g' \
    -e 's/\bstd::hash\b/core::hash/g' -e 's/\bstd::cell\b/core::cell/g' \
    -e 's/\bstd::marker\b/core::marker/g' -e 's/\bstd::any\b/core::any/g' \
    -e 's/\bstd::ptr\b/core::ptr/g' -e 's/\bstd::num\b/core::num/g' \
    -e 's/\bstd::str\b/core::str/g' -e 's/\bstd::char\b/core::char/g' \
    -e 's/\bstd::array\b/core::array/g' -e 's/\bstd::slice\b/core::slice/g' \
    -e 's/\bstd::result\b/core::result/g' -e 's/\bstd::time\b/core::time/g' \
    -e 's/\bstd::sync::atomic\b/core::sync::atomic/g' \
    -e 's/use std::collections::hash_map::Entry;/use hashbrown::hash_map::Entry;/' \
    -e 's/use std::collections::HashMap;/use hashbrown::HashMap;/' \
    -e 's/use std::collections::\{HashMap, HashSet\};/use hashbrown::{HashMap, HashSet};/' \
    -e 's/use std::collections::\{hash_map, HashMap\};/use hashbrown::{hash_map, HashMap};/' \
    -e 's/use std::collections::BinaryHeap;/use alloc::collections::BinaryHeap;/' \
    -e 's/use rustc_hash::FxHashMap;/use crate::fx::FxHashMap;/' \
    -e 's/use rustc_hash::FxHashSet;/use crate::fx::FxHashSet;/' \
    -e 's/use rustc_hash::\{FxHashMap, FxHashSet\};/use crate::fx::{FxHashMap, FxHashSet};/' \
    -e 's/use rustc_hash::\{FxHashSet, FxHashMap\};/use crate::fx::{FxHashSet, FxHashMap};/' \
    -e 's/rustc_hash::FxHashMap/crate::fx::FxHashMap/g' \
    -e 's/rustc_hash::FxHashSet/crate::fx::FxHashSet/g' \
    -e 's/use std::sync::OnceLock;/use crate::nostd_oncelock::OnceLock;/' \
    -e 's/impl std::error::Error/impl core::error::Error/g' \
    -e 's/dyn std::error::Error/dyn core::error::Error/g' \
    "$f"
done
clearck cranelift-codegen

# fx + once-lock shim modules
cat > $V/cranelift-codegen/src/fx.rs <<'EOF'
//! no_std Fx-hashed collections over hashbrown.
pub use rustc_hash::FxHasher;
pub use hashbrown::{HashMap, HashSet};
pub type FxHashMap<K, V> = hashbrown::HashMap<K, V, rustc_hash::FxBuildHasher>;
pub type FxHashSet<V> = hashbrown::HashSet<V, rustc_hash::FxBuildHasher>;
pub mod entry {
    pub type VacantEntry<'a, K, V> = hashbrown::hash_map::VacantEntry<'a, K, V, rustc_hash::FxBuildHasher>;
    pub type OccupiedEntry<'a, K, V> = hashbrown::hash_map::OccupiedEntry<'a, K, V, rustc_hash::FxBuildHasher>;
    pub use hashbrown::hash_map::Entry;
}
EOF
cat > $V/cranelift-codegen/src/nostd_oncelock.rs <<'EOF'
//! no_std single-threaded OnceLock.
pub struct OnceLock<T> { cell: core::cell::UnsafeCell<Option<T>> }
unsafe impl<T> Sync for OnceLock<T> {}
impl<T> OnceLock<T> {
    pub const fn new() -> Self { Self { cell: core::cell::UnsafeCell::new(None) } }
    pub fn get_or_init<F: FnOnce() -> T>(&self, f: F) -> &T {
        unsafe { let p = self.cell.get(); if (*p).is_none() { *p = Some(f()); } (*p).as_ref().unwrap() }
    }
}
EOF
grep -q 'mod nostd_oncelock;' $V/cranelift-codegen/src/lib.rs || \
  sed -i 's/#\[macro_use\]\nmod machinst;//' $V/cranelift-codegen/src/lib.rs
python3 - $V/cranelift-codegen/src/lib.rs <<'PY'
import sys
p=sys.argv[1]; s=open(p).read()
if 'mod nostd_oncelock;' not in s:
    s=s.replace('#[macro_use]\nmod machinst;','#[macro_use]\nmod machinst;\nmod nostd_oncelock;\npub mod fx;',1)
open(p,'w').write(s)
PY


# HashMap default hasher -> Fx (no ahash): alias in lib.rs
python3 - $V/cranelift-codegen/src/lib.rs <<'PY'
import sys
p=sys.argv[1]; s=open(p).read()
if 'HbHashMap' not in s and 'use hashbrown::{hash_map, HashMap};' in s:
    s=s.replace('use hashbrown::{hash_map, HashMap};','use hashbrown::hash_map;\npub use hashbrown::HashMap as HbHashMap;\npub type HashMap<K, V> = HbHashMap<K, V, rustc_hash::FxBuildHasher>;')
    open(p,'w').write(s)
PY

# timing.rs: thread_local -> OnceLock, core/alloc
python3 - $V/cranelift-codegen/src/timing.rs <<'PY'
import sys
p=sys.argv[1]; s=open(p).read()
s=s.replace('use std::time::Duration;','use core::time::Duration;')
s=s.replace('''// Information about passes in a single thread.
thread_local! {
    static PROFILER: RefCell<Box<dyn Profiler>> = RefCell::new(Box::new(DefaultProfiler));
}''','static PROFILER: crate::nostd_oncelock::OnceLock<RefCell<Box<dyn Profiler>>> = crate::nostd_oncelock::OnceLock::new();\nfn profiler() -> &\'static RefCell<Box<dyn Profiler>> { PROFILER.get_or_init(|| RefCell::new(Box::new(DefaultProfiler))) }')
s=s.replace('''// Information about passes in a single thread.
thread_local! {
    static PASS_TIME: RefCell<PassTimes> = RefCell::new(Default::default());
}''','static PASS_TIME: crate::nostd_oncelock::OnceLock<RefCell<PassTimes>> = crate::nostd_oncelock::OnceLock::new();\nfn pass_time() -> &\'static RefCell<PassTimes> { PASS_TIME.get_or_init(|| RefCell::new(Default::default())) }')
s=s.replace('PROFILER.with(|profiler| core::mem::replace(&mut *profiler.borrow_mut(), new_profiler))','core::mem::replace(&mut *profiler().borrow_mut(), new_profiler)')
s=s.replace('PROFILER.with(|profiler| profiler.borrow().start_pass(pass))','profiler().borrow().start_pass(pass)')
s=s.replace('PASS_TIME.with(|rc| mem::take(&mut *rc.borrow_mut()))','mem::take(&mut *pass_time().borrow_mut())')
s=s.replace('''#[cfg(not(feature = "timing"))]
mod disabled {
    use super::{DefaultProfiler, Pass, Profiler};
    use std::any::Any;
    use std::boxed::Box;''','''#[cfg(not(feature = "timing"))]
mod disabled {
    use super::{DefaultProfiler, Pass, Profiler};
    use core::any::Any;
    use alloc::boxed::Box;''')
open(p,'w').write(s)
PY

# 7. float -> libm
python3 - $V/cranelift-codegen/src/ir/immediates.rs <<'PY'
import sys
p=sys.argv[1]; s=open(p).read()
s=s.replace('self.$as_float().ceil()','libm::ceil(self.$as_float() as f64) as _')
s=s.replace('self.$as_float().floor()','libm::floor(self.$as_float() as f64) as _')
s=s.replace('self.$as_float().trunc()','libm::trunc(self.$as_float() as f64) as _')
s=s.replace('self.$as_float().round_ties_even()','libm::rint(self.$as_float() as f64) as _')
s=s.replace('self.$as_float().sqrt()','libm::sqrt(self.$as_float() as f64) as _')
open(p,'w').write(s)
PY

# 8. x64 unwind gating
sed -i 's/pub mod unwind;/#[cfg(feature = "unwind")]\npub mod unwind;/' $V/cranelift-codegen/src/isa/x64/inst/mod.rs
sed -i 's/pub use inst::unwind::systemv::create_cie;/#[cfg(feature = "unwind")]\npub use inst::unwind::systemv::create_cie;/' $V/cranelift-codegen/src/isa/x64/mod.rs
python3 - $V/cranelift-codegen/src/isa/x64/mod.rs <<'PY'
import sys
p=sys.argv[1]; s=open(p).read()
s=s.replace('pub fn emit_unwind_info(\n    buffer:','#[cfg(feature = "unwind")]\npub fn emit_unwind_info(\n    buffer:')
open(p,'w').write(s)
PY
python3 - $V/cranelift-codegen/src/machinst/vcode.rs <<'PY'
import sys
p=sys.argv[1]; s=open(p).read()
s=s.replace('''                let caller_sp_to_cfa_offset =
                    crate::isa::unwind::systemv::caller_sp_to_cfa_offset();''','''                #[cfg(feature = "unwind")]
                let caller_sp_to_cfa_offset =
                    crate::isa::unwind::systemv::caller_sp_to_cfa_offset();
                #[cfg(not(feature = "unwind"))]
                let caller_sp_to_cfa_offset = 0u32;''')
open(p,'w').write(s)
PY
python3 - $V/cranelift-codegen/src/isa/unwind.rs <<'PY'
import sys
p=sys.argv[1]; s=open(p).read()
s=s.replace('''/// CFA-based unwind information used on SystemV.
pub type CfaUnwindInfo = systemv::UnwindInfo;''','''/// CFA-based unwind information used on SystemV.
#[cfg(feature = "unwind")]
pub type CfaUnwindInfo = systemv::UnwindInfo;''')
open(p,'w').write(s)
PY

# scoped_hash_map entry types + bound
python3 - $V/cranelift-codegen/src/scoped_hash_map.rs <<'PY'
import sys
p=sys.argv[1]; s=open(p).read()
s=s.replace('super::hash_map::OccupiedEntry','crate::fx::entry::OccupiedEntry')
s=s.replace('super::hash_map::VacantEntry','crate::fx::entry::VacantEntry')
s=s.replace('super::hash_map::Entry','crate::fx::entry::Entry')
s=s.replace("impl<'a, K, V> VacantEntry<'a, K, V> {","impl<'a, K, V> VacantEntry<'a, K, V>\nwhere\n    K: core::hash::Hash + Eq,\n{")
open(p,'w').write(s)
PY
clearck cranelift-codegen

# 9. generators emit core: isle + meta
sed -i 's/"use std::marker::PhantomData;"/"use core::marker::PhantomData;"/' $V/cranelift-isle/src/codegen.rs
sed -i -e 's/std::marker::PhantomData/core::marker::PhantomData/g' \
       -e 's/std::vec::Vec/alloc::vec::Vec/g' \
       -e 's/std::ops::DerefMut/core::ops::DerefMut/g' \
       -e 's/std::ops::Deref/core::ops::Deref/g' \
       -e 's/std::cmp::Ordering/core::cmp::Ordering/g' \
       -e 's/std::cmp::Reverse/core::cmp::Reverse/g' $V/cranelift-isle/src/codegen.rs
clearck cranelift-isle
sed -i 's/std::slice::from_ref/core::slice::from_ref/g' $V/cranelift-codegen-meta/src/gen_inst.rs
clearck cranelift-codegen-meta


# point bare hashbrown::HashMap users at Fx alias
for f in $V/cranelift-codegen/src/machinst/vcode.rs $V/cranelift-codegen/src/machinst/abi.rs; do
  sed -i 's/use hashbrown::HashMap;/use crate::fx::FxHashMap as HashMap;/' $f
done
# dedupe any double HbHashMap definition
python3 - $V/cranelift-codegen/src/lib.rs <<'PY'
import sys
p=sys.argv[1]; s=open(p).read()
dup='pub use hashbrown::HashMap as HbHashMap;\npub type HashMap<K, V> = HbHashMap<K, V, rustc_hash::FxBuildHasher>;'
s=s.replace(dup+'\n'+dup, dup)
open(p,'w').write(s)
PY
clearck cranelift-codegen

echo "=== ALL no_std patches applied ==="
