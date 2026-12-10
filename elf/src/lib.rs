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
const EHDR_SIZE: usize = 64;
const PHDR_SIZE: usize = 56;

fn w16(v: &mut Vec<u8>, x: u16) { v.extend_from_slice(&x.to_le_bytes()); }
fn w32(v: &mut Vec<u8>, x: u32) { v.extend_from_slice(&x.to_le_bytes()); }
fn w64(v: &mut Vec<u8>, x: u64) { v.extend_from_slice(&x.to_le_bytes()); }

/// Build a loadable easyos ELF from a flat code+data blob. `entry_off` is the
/// offset of the program entry within `blob`. `base` is the vaddr to map at.
pub fn build_elf(blob: &[u8], entry_off: u64, base: u64) -> Vec<u8> {
    let phoff = EHDR_SIZE as u64;
    let phnum: u16 = 1;
    // segment starts right after header + program headers, page-aligned.
    let seg_hdr_room = phoff + (phnum as u64) * PHDR_SIZE as u64;
    let seg_file_off = (seg_hdr_room + 0xfff) & !0xfffu64; // page align
    let entry = base + entry_off;

    let mut out = Vec::with_capacity(seg_file_off as usize + blob.len());

    // ---- ELF header (e_ident + 64-byte fields) ----
    out.extend_from_slice(&[0x7f, b'E', b'L', b'F', ELFCLASS64, ELFDATA2LSB, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    w16(&mut out, ET_EXEC); // e_type
    w16(&mut out, EM_X86_64); // e_machine
    w32(&mut out, 1); // e_version
    w64(&mut out, entry); // e_entry
    w64(&mut out, phoff); // e_phoff
    w64(&mut out, 0); // e_shoff (no sections)
    w32(&mut out, 0); // e_flags
    w16(&mut out, EHDR_SIZE as u16); // e_ehsize
    w16(&mut out, PHDR_SIZE as u16); // e_phentsize
    w16(&mut out, phnum); // e_phnum
    w16(&mut out, 64); // e_shentsize
    w16(&mut out, 0); // e_shnum
    w16(&mut out, 0); // e_shstrndx

    // ---- one PT_LOAD program header ----
    assert_eq!(out.len(), EHDR_SIZE);
    w32(&mut out, PT_LOAD); // p_type
    w32(&mut out, 5); // p_flags = R|X (read+execute)
    w64(&mut out, seg_file_off); // p_offset
    w64(&mut out, base); // p_vaddr
    w64(&mut out, base); // p_paddr
    w64(&mut out, blob.len() as u64); // p_filesz
    w64(&mut out, blob.len() as u64); // p_memsz
    w64(&mut out, 0x1000); // p_align
    // pad from end of program headers to the page-aligned segment offset
    while (out.len() as u64) < seg_file_off {
        out.push(0);
    }
    assert_eq!(out.len(), seg_file_off as usize);

    // ---- segment payload ----
    out.extend_from_slice(blob);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_is_valid_elf64() {
        let blob = [0x90u8, 0x90, 0xc3]; // nop nop ret
        let elf = build_elf(&blob, 0, USER_BASE);
        assert_eq!(&elf[0..4], b"\x7fELF");
        assert_eq!(elf[4], ELFCLASS64);
        assert_eq!(elf[5], ELFDATA2LSB);
        // e_type, e_machine
        assert_eq!(u16::from_le_bytes([elf[16], elf[17]]), ET_EXEC);
        assert_eq!(u16::from_le_bytes([elf[18], elf[19]]), EM_X86_64);
        // e_entry
        assert_eq!(u64::from_le_bytes(elf[24..32].try_into().unwrap()), USER_BASE);
        // e_phnum
        assert_eq!(u16::from_le_bytes([elf[56], elf[57]]), 1);
        // first phdr p_type == PT_LOAD
        let ph = 64;
        assert_eq!(u32::from_le_bytes(elf[ph..ph + 4].try_into().unwrap()), PT_LOAD);
    }

    #[test]
    fn segment_payload_roundtrips() {
        let blob = [1u8, 2, 3, 4, 5];
        let elf = build_elf(&blob, 2, USER_BASE);
        let ph = 64;
        let off = u64::from_le_bytes(elf[ph + 8..ph + 16].try_into().unwrap()) as usize;
        let fsz = u64::from_le_bytes(elf[ph + 32..ph + 40].try_into().unwrap()) as usize;
        assert_eq!(&elf[off..off + fsz], &blob);
        // entry = base + entry_off
        let entry = u64::from_le_bytes(elf[24..32].try_into().unwrap());
        assert_eq!(entry, USER_BASE + 2);
    }
}