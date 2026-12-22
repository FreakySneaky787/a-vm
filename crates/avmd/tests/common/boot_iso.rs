// SPDX-License-Identifier: Apache-2.0

//! A tiny bootable ISO for tests that boot a CD-ROM without a download.
//! The `avmd` tests and the desktop end-to-end tests both include it.

/// What the boot sector of [`boot_iso`] prints on the first serial port.
pub const BOOT_ISO_MESSAGE: &str = "A-VM CD-ROM boot ok";

/// A minimal bootable ISO 9660 image, built here so that the CD-ROM tests
/// need no download: a primary volume descriptor, an El Torito boot record
/// and catalog, and a "no emulation" boot sector that prints
/// [`BOOT_ISO_MESSAGE`] on COM1 and halts. BIOS (SeaBIOS) boots it.
pub fn boot_iso() -> Vec<u8> {
    const SECTOR: usize = 2048;
    const SECTORS: usize = 21;
    let mut iso = vec![0u8; SECTORS * SECTOR];
    let descriptor = |iso: &mut Vec<u8>, sector: usize, kind: u8| {
        let at = sector * SECTOR;
        iso[at] = kind;
        iso[at + 1..at + 6].copy_from_slice(b"CD001");
        iso[at + 6] = 1;
        at
    };
    // Primary volume descriptor: volume size and block size (both-endian).
    let pvd = descriptor(&mut iso, 16, 1);
    iso[pvd + 80..pvd + 84].copy_from_slice(&(SECTORS as u32).to_le_bytes());
    iso[pvd + 84..pvd + 88].copy_from_slice(&(SECTORS as u32).to_be_bytes());
    iso[pvd + 128..pvd + 130].copy_from_slice(&(SECTOR as u16).to_le_bytes());
    iso[pvd + 130..pvd + 132].copy_from_slice(&(SECTOR as u16).to_be_bytes());
    // El Torito boot record, pointing at the catalog in sector 19.
    let record = descriptor(&mut iso, 17, 0);
    iso[record + 7..record + 30].copy_from_slice(b"EL TORITO SPECIFICATION");
    iso[record + 0x47..record + 0x4B].copy_from_slice(&19u32.to_le_bytes());
    descriptor(&mut iso, 18, 255);
    // Boot catalog: validation entry (its 16-bit words sum to zero), then
    // the bootable default entry: no emulation, default load segment 0x7C0,
    // one 512-byte sector from sector 20.
    let cat = 19 * SECTOR;
    iso[cat] = 1;
    iso[cat + 4..cat + 13].copy_from_slice(b"A-VM TEST");
    iso[cat + 0x1E] = 0x55;
    iso[cat + 0x1F] = 0xAA;
    let sum = (0..16).fold(0u16, |acc, i| {
        acc.wrapping_add(u16::from_le_bytes([iso[cat + 2 * i], iso[cat + 2 * i + 1]]))
    });
    iso[cat + 0x1C..cat + 0x1E].copy_from_slice(&0u16.wrapping_sub(sum).to_le_bytes());
    iso[cat + 0x20] = 0x88;
    iso[cat + 0x26..cat + 0x28].copy_from_slice(&1u16.to_le_bytes());
    iso[cat + 0x28..cat + 0x2C].copy_from_slice(&20u32.to_le_bytes());
    // 16-bit real-mode boot code, position independent (SeaBIOS jumps to
    // 07C0:0000):
    //   cld; push cs; pop ds
    //   mov dx, 0x3FB; mov al, 3; out dx, al    ; COM1: 8N1, DLAB off
    //   call next; next: pop si; add si, msg - next
    //   mov dx, 0x3F8
    //   loop: lodsb; test al, al; jz done; out dx, al; jmp loop
    //   done: cli; hlt; jmp done
    //   msg: db BOOT_ISO_MESSAGE, 13, 10, 0
    let code: [u8; 31] = [
        0xFC, 0x0E, 0x1F, 0xBA, 0xFB, 0x03, 0xB0, 0x03, 0xEE, 0xE8, 0x00, 0x00, 0x5E, 0x83, 0xC6,
        19, 0xBA, 0xF8, 0x03, 0xAC, 0x84, 0xC0, 0x74, 0x03, 0xEE, 0xEB, 0xF8, 0xFA, 0xF4, 0xEB,
        0xFC,
    ];
    let boot = 20 * SECTOR;
    iso[boot..boot + code.len()].copy_from_slice(&code);
    let msg = format!("{BOOT_ISO_MESSAGE}\r\n\0");
    iso[boot + code.len()..boot + code.len() + msg.len()].copy_from_slice(msg.as_bytes());
    iso
}
