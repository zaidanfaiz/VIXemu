//! Built-in minimal x86-64 PE32+ executable for end-to-end FEXCore + HLE
//! smoke testing on Android without needing any external game binary.
//!
//! Machine code executed at entry (`0x1000`):
//! 1. `sub rsp, 0x28`
//! 2. `mov rax, gs:[0x30]` (reads TEB self-pointer)
//! 3. `call [GetCurrentThreadId]`
//! 4. `call [VirtualAlloc](0, 4096, MEM_COMMIT|MEM_RESERVE, PAGE_READWRITE)`
//! 5. `call [ExitProcess](0)`

/// Builds a valid 2 KiB x86-64 PE32+ image importing `GetCurrentThreadId`,
/// `VirtualAlloc`, and `ExitProcess` from `kernelbase.dll`.
pub fn build_selftest_pe() -> Vec<u8> {
    let mut img = vec![0u8; 0x800];

    let put_u16 = |buf: &mut [u8], off: usize, v: u16| {
        buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
    };
    let put_u32 = |buf: &mut [u8], off: usize, v: u32| {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    };
    let put_u64 = |buf: &mut [u8], off: usize, v: u64| {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    };

    // DOS header
    img[0..2].copy_from_slice(b"MZ");
    put_u32(&mut img, 0x3C, 0x80);

    // PE signature + COFF header at 0x80
    img[0x80..0x84].copy_from_slice(b"PE\0\0");
    put_u16(&mut img, 0x84, 0x8664); // AMD64
    put_u16(&mut img, 0x86, 2); // NumberOfSections
    put_u16(&mut img, 0x94, 0xF0); // SizeOfOptionalHeader
    put_u16(&mut img, 0x96, 0x0022); // EXECUTABLE_IMAGE | LARGE_ADDRESS_AWARE

    // OptionalHeader64 at 0x98
    let opt = 0x98;
    put_u16(&mut img, opt, 0x020B); // PE32+
    put_u32(&mut img, opt + 16, 0x1000); // AddressOfEntryPoint
    put_u64(&mut img, opt + 24, 0x0000_0001_4000_0000); // ImageBase
    put_u32(&mut img, opt + 32, 0x1000); // SectionAlignment
    put_u32(&mut img, opt + 36, 0x0200); // FileAlignment
    put_u16(&mut img, opt + 40, 6); // MajorOperatingSystemVersion
    put_u16(&mut img, opt + 48, 6); // MajorSubsystemVersion
    put_u32(&mut img, opt + 56, 0x3000); // SizeOfImage
    put_u32(&mut img, opt + 60, 0x0400); // SizeOfHeaders
    put_u16(&mut img, opt + 68, 3); // Subsystem: CUI
    put_u64(&mut img, opt + 72, 0x10_0000); // SizeOfStackReserve
    put_u64(&mut img, opt + 80, 0x4000); // SizeOfStackCommit
    put_u64(&mut img, opt + 88, 0x10_0000); // SizeOfHeapReserve
    put_u64(&mut img, opt + 96, 0x1000); // SizeOfHeapCommit
    put_u32(&mut img, opt + 108, 16); // NumberOfRvaAndSizes

    // DataDirectory[1]: Import Table @ RVA 0x2000
    put_u32(&mut img, opt + 112 + 8, 0x2000);
    put_u32(&mut img, opt + 112 + 12, 40);
    // DataDirectory[12]: IAT @ RVA 0x2080
    put_u32(&mut img, opt + 112 + 96, 0x2080);
    put_u32(&mut img, opt + 112 + 100, 32);

    // Section 0: .text @ 0x188
    let s0 = 0x188;
    img[s0..s0 + 5].copy_from_slice(b".text");
    put_u32(&mut img, s0 + 8, 0x1000); // VirtualSize
    put_u32(&mut img, s0 + 12, 0x1000); // VirtualAddress
    put_u32(&mut img, s0 + 16, 0x0200); // SizeOfRawData
    put_u32(&mut img, s0 + 20, 0x0400); // PointerToRawData
    put_u32(&mut img, s0 + 36, 0x6000_0020); // CODE | EXECUTE | READ

    // Section 1: .idata @ 0x1B0
    let s1 = 0x1B0;
    img[s1..s1 + 6].copy_from_slice(b".idata");
    put_u32(&mut img, s1 + 8, 0x1000); // VirtualSize
    put_u32(&mut img, s1 + 12, 0x2000); // VirtualAddress
    put_u32(&mut img, s1 + 16, 0x0200); // SizeOfRawData
    put_u32(&mut img, s1 + 20, 0x0600); // PointerToRawData
    put_u32(&mut img, s1 + 36, 0xC000_0040); // INITIALIZED_DATA | READ | WRITE

    // .text x86-64 machine code @ file offset 0x400 (RVA 0x1000)
    let code: [u8; 57] = [
        0x48, 0x83, 0xEC, 0x28, // sub rsp, 0x28
        0x65, 0x48, 0x8B, 0x04, 0x25, 0x30, 0x00, 0x00, 0x00, // mov rax, gs:[0x30]
        0xFF, 0x15, 0x6D, 0x10, 0x00, 0x00, // call [rip+0x106D] -> 0x2080 (GetCurrentThreadId)
        0x31, 0xC9, // xor ecx, ecx
        0xBA, 0x00, 0x10, 0x00, 0x00, // mov edx, 0x1000
        0x41, 0xB8, 0x00, 0x30, 0x00, 0x00, // mov r8d, 0x3000 (MEM_COMMIT | MEM_RESERVE)
        0x41, 0xB9, 0x04, 0x00, 0x00, 0x00, // mov r9d, 0x04 (PAGE_READWRITE)
        0xFF, 0x15, 0x5C, 0x10, 0x00, 0x00, // call [rip+0x105C] -> 0x2088 (VirtualAlloc)
        0x31, 0xC9, // xor ecx, ecx (exit code 0)
        0xFF, 0x15, 0x5C, 0x10, 0x00, 0x00, // call [rip+0x105C] -> 0x2090 (ExitProcess)
        0x48, 0x83, 0xC4, 0x28, // add rsp, 0x28
        0xC3, // ret
    ];
    img[0x400..0x400 + code.len()].copy_from_slice(&code);

    // .idata @ file offset 0x600 (RVA 0x2000)
    let idata = 0x600;
    // ImportDescriptor 0
    put_u32(&mut img, idata, 0x2040); // OriginalFirstThunk (ILT)
    put_u32(&mut img, idata + 12, 0x20C0); // Name ("kernelbase.dll")
    put_u32(&mut img, idata + 16, 0x2080); // FirstThunk (IAT)

    // ILT @ 0x2040 and IAT @ 0x2080
    for table in [idata + 0x40, idata + 0x80] {
        put_u64(&mut img, table, 0x20E0);
        put_u64(&mut img, table + 8, 0x2100);
        put_u64(&mut img, table + 16, 0x2120);
        put_u64(&mut img, table + 24, 0);
    }

    // DLL name @ 0x20C0
    img[idata + 0xC0..idata + 0xC0 + 15].copy_from_slice(b"kernelbase.dll\0");
    // Hint/Name entries @ 0x20E0, 0x2100, 0x2120
    img[idata + 0xE2..idata + 0xE2 + 19].copy_from_slice(b"GetCurrentThreadId\0");
    img[idata + 0x102..idata + 0x102 + 13].copy_from_slice(b"VirtualAlloc\0");
    img[idata + 0x122..idata + 0x122 + 12].copy_from_slice(b"ExitProcess\0");

    img
}
