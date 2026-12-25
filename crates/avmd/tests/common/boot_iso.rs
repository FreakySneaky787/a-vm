// SPDX-License-Identifier: Apache-2.0

//! A tiny bootable ISO for tests that boot a CD-ROM without a download.
//! The `avmd` tests and the desktop end-to-end tests both include it.

/// What the boot sector of [`boot_iso`] prints on the first serial port.
pub const BOOT_ISO_MESSAGE: &str = "A-VM CD-ROM boot ok";

/// What the boot sector of [`disk_boot_sector`] prints there.
#[allow(dead_code)] // Not every test that includes this file uses it.
pub const BOOT_DISK_MESSAGE: &str = "A-VM disk boot ok";

/// A boot sector for a disk that prints [`BOOT_DISK_MESSAGE`] on COM1 and
/// halts.
#[allow(dead_code)]
pub fn disk_boot_sector() -> [u8; 512] {
    let mut sector = [0u8; 512];
    let msg = format!("{BOOT_DISK_MESSAGE}\r\n\0");
    sector[..PRINT_AND_HALT.len()].copy_from_slice(&PRINT_AND_HALT);
    sector[PRINT_AND_HALT.len()..PRINT_AND_HALT.len() + msg.len()].copy_from_slice(msg.as_bytes());
    sector[510..].copy_from_slice(&[0x55, 0xAA]);
    sector
}

/// [`boot_iso`] as an installer: after its message it writes
/// [`disk_boot_sector`] to the first disk through the BIOS, then halts.
#[allow(dead_code)]
pub fn installer_iso() -> Vec<u8> {
    let mut iso = boot_iso();
    // The BIOS loads two sectors: the code and the sector to write.
    iso[19 * 2048 + 0x26] = 2;
    let boot = 20 * 2048;
    let mut code = PRINT_AND_HALT[..PRINT_AND_HALT.len() - 4].to_vec();
    // The message moves behind the longer code.
    code[15] += 19;
    let msg = format!("{BOOT_ISO_MESSAGE}\r\n\0");
    // si points behind the message now; the sector to write is `ahead` bytes
    // further, wherever the BIOS loaded us:
    // push cs; pop es; mov bx, si; add bx, ahead; mov ax, 0x0301 (write one
    // sector); mov cx, 1; mov dx, 0x80; int 0x13; cli; hlt; jmp to the cli
    let ahead = u16::try_from(512 - (code.len() + 23 + msg.len())).unwrap();
    code.extend([0x0E, 0x07, 0x89, 0xF3, 0x81, 0xC3]);
    code.extend(ahead.to_le_bytes());
    code.extend([
        0xB8, 0x01, 0x03, 0xB9, 0x01, 0x00, 0xBA, 0x80, 0x00, 0xCD, 0x13, 0xFA, 0xF4, 0xEB, 0xFC,
    ]);
    code.extend(msg.as_bytes());
    iso[boot..boot + code.len()].copy_from_slice(&code);
    iso[boot + 512..boot + 1024].copy_from_slice(&disk_boot_sector());
    iso
}

/// [`boot_iso`] as a typewriter: after its message it shows every key on the
/// screen, with a blinking cursor, and sends its character to COM1.
#[allow(dead_code)]
pub fn typing_iso() -> Vec<u8> {
    let mut iso = boot_iso();
    let boot = 20 * 2048;
    let mut code = PRINT_AND_HALT[..PRINT_AND_HALT.len() - 4].to_vec();
    // xor bx, bx; again: xor ax, ax; int 0x16 (wait for a key); mov dx,
    // 0x3F8; out dx, al; mov ah, 0x0E; int 0x10 (show it); jmp again
    code.extend([
        0x31, 0xDB, 0x31, 0xC0, 0xCD, 0x16, 0xBA, 0xF8, 0x03, 0xEE, 0xB4, 0x0E, 0xCD, 0x10, 0xEB,
        0xF2,
    ]);
    // The message moves behind the longer code; `next` is at 12.
    code[15] = u8::try_from(code.len() - 12).unwrap();
    code.extend(format!("{BOOT_ISO_MESSAGE}\r\n\0").as_bytes());
    iso[boot..boot + code.len()].copy_from_slice(&code);
    iso
}

/// 16-bit real-mode code, position independent; the text follows it:
///   cld; push cs; pop ds
///   mov dx, 0x3FB; mov al, 3; out dx, al    ; COM1: 8N1, DLAB off
///   call next; next: pop si; add si, msg - next
///   mov dx, 0x3F8
///   loop: lodsb; test al, al; jz done; out dx, al; jmp loop
///   done: cli; hlt; jmp done
///   msg: db text, 13, 10, 0
const PRINT_AND_HALT: [u8; 31] = [
    0xFC, 0x0E, 0x1F, 0xBA, 0xFB, 0x03, 0xB0, 0x03, 0xEE, 0xE8, 0x00, 0x00, 0x5E, 0x83, 0xC6, 19,
    0xBA, 0xF8, 0x03, 0xAC, 0x84, 0xC0, 0x74, 0x03, 0xEE, 0xEB, 0xF8, 0xFA, 0xF4, 0xEB, 0xFC,
];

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
    let code = PRINT_AND_HALT;
    let boot = 20 * SECTOR;
    iso[boot..boot + code.len()].copy_from_slice(&code);
    let msg = format!("{BOOT_ISO_MESSAGE}\r\n\0");
    iso[boot + code.len()..boot + code.len() + msg.len()].copy_from_slice(msg.as_bytes());
    iso
}
