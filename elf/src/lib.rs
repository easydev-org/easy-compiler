//! # easy-elf — minimal `no_std` ELF64 writer for easyos user programs.
//!
//! cranelift-object (the usual object/ELF emitter) depends on `std`, so under
//! `no_std` we emit the ELF ourselves. Easyos's loader (src/elf.rs) is simple:
//! it wants an `ET_EXEC`, non-PIE, no `PT_INTERP`, no `PT_DYNAMIC` binary and
//! copies every `PT_LOAD` segment. This writer produces exactly that:
//!   * one `PT_LOAD` (R+X) covering the code + read-only data blob,
//!   * entry point = program base (userland loads at 0x8_0000_0000).
//!
//! Layout: [ELF header][program headers][segment: code...]. All bytes assembled
//! in an `alloc::Vec<u8>`; no std, no file I/O.

#![no_std]
extern crate alloc;
use alloc::vec::Vec;

pub const ELFCLASS64: u8 = 2;
pub const ELFDATA2LSB: u8 = 1;
pub const ET_EXEC: u16 = 2;
pub const EM_X86_64: u16 = 62;
pub const PT_LOAD: u32 = 1;
/// Base virtual address easyos maps user programs at (matches the toolchain).
pub const USER_BASE: u64 = 0x80_0000_0000;

/// Offset (relative to the program base) of an optional writable data segment used for runtime
/// scratch (e.g. the native generator yield buffer). Fixed so codegen can reference it as an
/// absolute constant without knowing the code size.
pub const DATA_OFFSET: u64 = 0x0100_0000;

/// Target OS for the produced executable — only the base address / entry
/// convention differ; the ELF machinery is identical (the "thin OS adaptation").
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    /// easyos user program: mapped at 0x80_0000_0000, entry = base.
    Easyos,
    /// Linux ELF: conventional ET_EXEC base 0x400000, entry = declared _start.
    Linux,
}

impl Target {
    pub fn base(self) -> u64 {
        match self {
            Target::Easyos => 0x80_0000_0000,
            Target::Linux => 0x40_0000,
        }
    }
}

/// Build a loadable ELF for `target` from a flat code blob. `entry_off` is the
/// offset of the entry within `blob`.
pub fn build_for(target: Target, blob: &[u8], entry_off: u64) -> Vec<u8> {
    build_elf(blob, entry_off, target.base())
}

/// Like `build_for`, but also maps a zero-filled writable data segment of `data_len` bytes at
/// `target.base() + DATA_OFFSET` (R|W). Used for runtime scratch such as the native generator
/// yield buffer. `codegen` references that area via `base + DATA_OFFSET`.
pub fn build_for_data(target: Target, blob: &[u8], entry_off: u64, data_len: u64) -> Vec<u8> {
    if data_len == 0 { return build_for(target, blob, entry_off); }
    let base = target.base();
    let phoff = EHDR_SIZE as u64;
    let phnum: u16 = 2;
    let code_off = (phoff + (phnum as u64) * PHDR_SIZE as u64) as usize; // 64 + 2*56 = 176
    let total = code_off + blob.len();
    let entry = base + code_off as u64 + entry_off;
    let data_vaddr = base + DATA_OFFSET;

    let mut out = Vec::with_capacity(total);
    // ELF header
    out.extend_from_slice(&[0x7f, b'E', b'L', b'F', ELFCLASS64, ELFDATA2LSB, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    w16(&mut out, ET_EXEC);
    w16(&mut out, EM_X86_64);
    w32(&mut out, 1);
    w64(&mut out, entry);
    w64(&mut out, phoff);
    w64(&mut out, 0);
    w32(&mut out, 0);
    w16(&mut out, EHDR_SIZE as u16);
    w16(&mut out, PHDR_SIZE as u16);
    w16(&mut out, phnum);
    w16(&mut out, 64);
    w16(&mut out, 0);
    w16(&mut out, 0);
    // PT_LOAD #0: R|X covering the whole file image [0,total) at base.
    w32(&mut out, PT_LOAD);
    w32(&mut out, 5);
    w64(&mut out, 0);
    w64(&mut out, base);
    w64(&mut out, base);
    w64(&mut out, total as u64);
    w64(&mut out, total as u64);
    w64(&mut out, 0x1000);
    // PT_LOAD #1: R|W zero-filled data segment at data_vaddr.
    w32(&mut out, PT_LOAD);
    w32(&mut out, 6);
    w64(&mut out, 0);
    w64(&mut out, data_vaddr);
    w64(&mut out, data_vaddr);
    w64(&mut out, 0);          // p_filesz = 0
    w64(&mut out, data_len);   // p_memsz
    w64(&mut out, 0x1000);
    assert_eq!(out.len(), code_off);
    out.extend_from_slice(blob);
    out
}

const EHDR_SIZE: usize = 64;
const PHDR_SIZE: usize = 56;

fn w16(v: &mut Vec<u8>, x: u16) { v.extend_from_slice(&x.to_le_bytes()); }
fn w32(v: &mut Vec<u8>, x: u32) { v.extend_from_slice(&x.to_le_bytes()); }
fn w64(v: &mut Vec<u8>, x: u64) { v.extend_from_slice(&x.to_le_bytes()); }

/// Build a loadable easyos ELF from a flat code+data blob. `entry_off` is the
/// offset of the program entry within `blob`. `base` is the vaddr to map at.
pub fn build_elf(blob: &[u8], entry_off: u64, base: u64) -> Vec<u8> {
    // Standard, loader-friendly layout shared by easyos and Linux: ONE PT_LOAD
    // that covers the entire file starting at offset 0 (so the ELF header is inside
    // the first mapped page — required by Linux execve). Code sits right after the
    // header + program headers.
    let phoff = EHDR_SIZE as u64;
    let phnum: u16 = 1;
    let code_off = (phoff + (phnum as u64) * PHDR_SIZE as u64) as usize; // 64 + 56 = 120
    let total = code_off + blob.len();
    let entry = base + code_off as u64 + entry_off;

    let mut out = Vec::with_capacity(total);

    // ---- ELF header ----
    out.extend_from_slice(&[0x7f, b'E', b'L', b'F', ELFCLASS64, ELFDATA2LSB, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    w16(&mut out, ET_EXEC);
    w16(&mut out, EM_X86_64);
    w32(&mut out, 1);
    w64(&mut out, entry);
    w64(&mut out, phoff);
    w64(&mut out, 0); // e_shoff
    w32(&mut out, 0); // e_flags
    w16(&mut out, EHDR_SIZE as u16);
    w16(&mut out, PHDR_SIZE as u16);
    w16(&mut out, phnum);
    w16(&mut out, 64);
    w16(&mut out, 0);
    w16(&mut out, 0);

    // ---- one PT_LOAD covering [0, total) at vaddr base ----
    assert_eq!(out.len(), EHDR_SIZE);
    w32(&mut out, PT_LOAD);
    w32(&mut out, 5); // R|X
    w64(&mut out, 0); // p_offset = 0 (covers the header)
    w64(&mut out, base); // p_vaddr
    w64(&mut out, base); // p_paddr
    w64(&mut out, total as u64); // p_filesz (whole file image)
    w64(&mut out, total as u64); // p_memsz
    w64(&mut out, 0x1000); // p_align
    assert_eq!(out.len(), code_off);

    // ---- code payload ----
    out.extend_from_slice(blob);
    out
}

/// Like `build_for_data`, but the data segment has `data_bytes` as its file image (written at
/// DATA_OFFSET) and is zero-extended to `data_len` bytes. Used for string literals in native codegen.
pub fn build_for_data_bytes(target: Target, blob: &[u8], entry_off: u64, data_bytes: &[u8], data_len: u64) -> Vec<u8> {
    let data_vaddr = target.base() + DATA_OFFSET;
    build_for_data_bytes_at(target, blob, entry_off, data_bytes, data_len, data_vaddr)
}

/// Like `build_for_data_bytes` but with an explicit data-segment virtual address (so the caller's
/// codegen absolute references match the loader mapping exactly).
pub fn build_for_data_bytes_at(target: Target, blob: &[u8], entry_off: u64, data_bytes: &[u8], data_len: u64, data_vaddr: u64) -> Vec<u8> {
    let base = target.base();
    let phoff = EHDR_SIZE as u64;
    let phnum: u16 = 2;
    let hdr_off = (phoff + (phnum as u64) * PHDR_SIZE as u64) as usize; // 176: code/data file content starts here
    let tail = code_off_align(hdr_off + blob.len());
    let total = tail + data_bytes.len();
    let entry = base + hdr_off as u64 + entry_off;

    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&[0x7f, b'E', b'L', b'F', ELFCLASS64, ELFDATA2LSB, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    w16(&mut out, ET_EXEC); w16(&mut out, EM_X86_64); w32(&mut out, 1);
    w64(&mut out, entry); w64(&mut out, phoff); w64(&mut out, 0); w32(&mut out, 0);
    w16(&mut out, EHDR_SIZE as u16); w16(&mut out, PHDR_SIZE as u16); w16(&mut out, phnum);
    w16(&mut out, 64); w16(&mut out, 0); w16(&mut out, 0);
    // PT_LOAD #0: R|X, file offset 0, vaddr base, covering headers+code.
    w32(&mut out, PT_LOAD); w32(&mut out, 5);
    w64(&mut out, 0); w64(&mut out, base); w64(&mut out, base);
    w64(&mut out, (hdr_off + blob.len()) as u64); w64(&mut out, (hdr_off + blob.len()) as u64); w64(&mut out, 0x1000);
    // PT_LOAD #1: R|W, file offset = tail (aligned), vaddr = base + aligned code end, filesz=data_bytes.
    let data_file_off = tail;
    w32(&mut out, PT_LOAD); w32(&mut out, 6);
    w64(&mut out, data_file_off as u64); w64(&mut out, data_vaddr); w64(&mut out, data_vaddr);
    w64(&mut out, data_bytes.len() as u64); w64(&mut out, data_len); w64(&mut out, 0x1000);
    assert_eq!(out.len(), hdr_off);
    out.extend_from_slice(blob);
    // pad to tail (page-align the data segment file offset to satisfy congruence).
    while out.len() < tail { out.push(0); }
    out.extend_from_slice(data_bytes);
    out
}
fn code_off_align(x: usize) -> usize { (x + 0xfff) & !0xfff }
fn data_off_aligned(code_end: usize) -> u64 { (code_end as u64 + 0xfff) & !0xfff }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_is_valid_elf64() {
        let blob = [0x90u8, 0x90, 0xc3];
        let elf = build_elf(&blob, 0, USER_BASE);
        assert_eq!(&elf[0..4], b"\x7fELF");
        assert_eq!(elf[4], ELFCLASS64);
        assert_eq!(u16::from_le_bytes([elf[16], elf[17]]), ET_EXEC);
        assert_eq!(u16::from_le_bytes([elf[18], elf[19]]), EM_X86_64);
        assert_eq!(u16::from_le_bytes([elf[56], elf[57]]), 1);
        let ph = 64;
        assert_eq!(u32::from_le_bytes(elf[ph..ph + 4].try_into().unwrap()), PT_LOAD);
        assert_eq!(u64::from_le_bytes(elf[ph + 8..ph + 16].try_into().unwrap()), 0);
    }

    #[test]
    fn code_follows_headers_and_entry_points_to_it() {
        let blob = [1u8, 2, 3, 4, 5];
        let elf = build_elf(&blob, 2, USER_BASE);
        let code_off = 64 + 56;
        assert_eq!(&elf[code_off..code_off + blob.len()], &blob);
        let ph = 64;
        let fsz = u64::from_le_bytes(elf[ph + 32..ph + 40].try_into().unwrap()) as usize;
        assert_eq!(fsz, elf.len());
        let entry = u64::from_le_bytes(elf[24..32].try_into().unwrap());
        assert_eq!(entry, USER_BASE + code_off as u64 + 2);
    }

    #[test]
    fn linux_base() {
        let elf = build_for(Target::Linux, &[0xc3], 0);
        let entry = u64::from_le_bytes(elf[24..32].try_into().unwrap());
        assert_eq!(entry, 0x400000 + 120);
    }
}
