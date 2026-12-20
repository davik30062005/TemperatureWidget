//! Nhúng icon (assets/app.ico) vào exe mà không cần windres / rc.exe:
//! tự dựng file object COFF có section .rsrc (RT_ICON + RT_GROUP_ICON) rồi đưa cho linker.

use std::path::PathBuf;

fn u16le(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn u32le(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = dir.join("assets").join("app.ico");
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Ok(ico) = std::fs::read(&ico_path) else { return };

    // ── Đọc .ico ──
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut images: Vec<(&[u8], [u8; 12])> = Vec::new(); // (dữ liệu, 12 byte đầu của mục thư mục)
    for i in 0..count {
        let e = &ico[6 + i * 16..6 + i * 16 + 16];
        let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        let mut head = [0u8; 12];
        head.copy_from_slice(&e[..12]);
        images.push((&ico[off..off + size], head));
    }
    // GRPICONDIR: giống header .ico nhưng mỗi mục kết thúc bằng ID (u16) thay vì offset
    let mut group = Vec::new();
    u16le(&mut group, 0);
    u16le(&mut group, 1);
    u16le(&mut group, count as u16);
    for (i, (_, head)) in images.iter().enumerate() {
        group.extend_from_slice(head);
        u16le(&mut group, (i + 1) as u16);
    }

    // ── Dựng cây thư mục tài nguyên ──
    // Lá: (type, id, dữ liệu)
    let mut leaves: Vec<(u16, u16, &[u8])> = images.iter().enumerate().map(|(i, (d, _))| (3u16, (i + 1) as u16, *d)).collect();
    leaves.push((14, 1, &group));

    let dir_size = |n: usize| 16 + 8 * n;
    let root_off = 0usize;
    let t3_off = root_off + dir_size(2);
    let t14_off = t3_off + dir_size(count);
    let lang_off0 = t14_off + dir_size(1);
    let data_entry_off0 = lang_off0 + leaves.len() * dir_size(1);
    let mut data_off = data_entry_off0 + leaves.len() * 16;
    let mut data_offs = Vec::new();
    for (_, _, d) in &leaves {
        data_off = (data_off + 7) & !7;
        data_offs.push(data_off);
        data_off += d.len();
    }
    let total = (data_off + 7) & !7;

    let mut sec: Vec<u8> = Vec::with_capacity(total);
    let dir_header = |v: &mut Vec<u8>, ids: u16| {
        u32le(v, 0); // Characteristics
        u32le(v, 0); // TimeDateStamp
        u16le(v, 0); // Major
        u16le(v, 0); // Minor
        u16le(v, 0); // NumberOfNamedEntries
        u16le(v, ids); // NumberOfIdEntries
    };
    const SUBDIR: u32 = 0x8000_0000;
    // gốc: RT_ICON(3), RT_GROUP_ICON(14) — xếp theo ID tăng dần
    dir_header(&mut sec, 2);
    u32le(&mut sec, 3);
    u32le(&mut sec, SUBDIR | t3_off as u32);
    u32le(&mut sec, 14);
    u32le(&mut sec, SUBDIR | t14_off as u32);
    // RT_ICON -> các ID
    dir_header(&mut sec, count as u16);
    for i in 0..count {
        u32le(&mut sec, (i + 1) as u32);
        u32le(&mut sec, SUBDIR | (lang_off0 + i * dir_size(1)) as u32);
    }
    // RT_GROUP_ICON -> ID 1
    dir_header(&mut sec, 1);
    u32le(&mut sec, 1);
    u32le(&mut sec, SUBDIR | (lang_off0 + count * dir_size(1)) as u32);
    // Ngôn ngữ (en-US) -> mục dữ liệu
    for i in 0..leaves.len() {
        dir_header(&mut sec, 1);
        u32le(&mut sec, 0x0409);
        u32le(&mut sec, (data_entry_off0 + i * 16) as u32);
    }
    // Mục dữ liệu: OffsetToData là RVA -> cần relocation ADDR32NB
    let mut relocs = Vec::new();
    for (i, (_, _, d)) in leaves.iter().enumerate() {
        relocs.push(sec.len() as u32);
        u32le(&mut sec, data_offs[i] as u32);
        u32le(&mut sec, d.len() as u32);
        u32le(&mut sec, 0);
        u32le(&mut sec, 0);
    }
    for (i, (_, _, d)) in leaves.iter().enumerate() {
        sec.resize(data_offs[i], 0);
        sec.extend_from_slice(d);
    }
    sec.resize(total, 0);

    // ── File COFF ──
    let mut obj = Vec::new();
    let sec_ptr = 20 + 40;
    let reloc_ptr = sec_ptr + sec.len();
    let sym_ptr = reloc_ptr + relocs.len() * 10;
    u16le(&mut obj, 0x8664); // AMD64
    u16le(&mut obj, 1); // 1 section
    u32le(&mut obj, 0);
    u32le(&mut obj, sym_ptr as u32);
    u32le(&mut obj, 1); // 1 symbol
    u16le(&mut obj, 0);
    u16le(&mut obj, 0);
    obj.extend_from_slice(b".rsrc\0\0\0");
    u32le(&mut obj, 0);
    u32le(&mut obj, 0);
    u32le(&mut obj, sec.len() as u32);
    u32le(&mut obj, sec_ptr as u32);
    u32le(&mut obj, reloc_ptr as u32);
    u32le(&mut obj, 0);
    u16le(&mut obj, relocs.len() as u16);
    u16le(&mut obj, 0);
    u32le(&mut obj, 0x4000_0040); // INITIALIZED_DATA | MEM_READ
    obj.extend_from_slice(&sec);
    for r in &relocs {
        u32le(&mut obj, *r);
        u32le(&mut obj, 0); // symbol 0 = .rsrc
        u16le(&mut obj, 3); // IMAGE_REL_AMD64_ADDR32NB
    }
    obj.extend_from_slice(b".rsrc\0\0\0");
    u32le(&mut obj, 0);
    u16le(&mut obj, 1); // section 1
    u16le(&mut obj, 0);
    obj.push(3); // IMAGE_SYM_CLASS_STATIC
    obj.push(0);
    u32le(&mut obj, 4); // string table rỗng

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("app_icon.o");
    std::fs::write(&out, obj).unwrap();
    println!("cargo:rustc-link-arg-bins={}", out.display());
}
