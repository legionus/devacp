// SPDX-License-Identifier: GPL-2.0-or-later

use super::*;

#[test]
fn builds_valid_cidata_iso_with_rock_ridge_names_and_exact_payloads() {
    let meta = b"instance-id: devacp-test\nlocal-hostname: devacp-vm\n";
    let user = b"#cloud-config\nssh_pwauth: false\n";
    let iso = build_nocloud_iso("cidata", &[("meta-data", meta), ("user-data", user)]).unwrap();

    assert_eq!(iso.len() % SECTOR_SIZE, 0);

    // PVD at sector 16.
    let pvd = &iso[16 * SECTOR_SIZE..17 * SECTOR_SIZE];
    assert_eq!(pvd[0], 1);
    assert_eq!(&pvd[1..6], b"CD001");
    assert_eq!(pvd[6], 1);
    let vol_id = std::str::from_utf8(&pvd[40..72]).unwrap().trim_end();
    assert_eq!(vol_id, "cidata");
    let root_lba_pvd = u32::from_le_bytes(pvd[158..162].try_into().unwrap());
    assert_eq!(root_lba_pvd, ROOT_DIR_SECTOR);

    // Terminator at sector 17.
    let term = &iso[17 * SECTOR_SIZE..18 * SECTOR_SIZE];
    assert_eq!(term[0], 255);
    assert_eq!(&term[1..6], b"CD001");

    // Walk root directory entries at sector 20 and verify SUSP SP + Rock Ridge NM + data extents.
    let dir_sec =
        &iso[ROOT_DIR_SECTOR as usize * SECTOR_SIZE..(ROOT_DIR_SECTOR as usize + 1) * SECTOR_SIZE];
    let mut off = 0usize;
    let mut saw_sp = false;
    let mut extracted: Vec<(String, Vec<u8>)> = Vec::new();
    while off < dir_sec.len() {
        let len = dir_sec[off] as usize;
        if len == 0 {
            break;
        }
        let rec = &dir_sec[off..off + len];
        let lba = u32::from_le_bytes(rec[2..6].try_into().unwrap()) as usize;
        let size = u32::from_le_bytes(rec[10..14].try_into().unwrap()) as usize;
        let flags = rec[25];
        let fi_len = rec[32] as usize;
        let fi = &rec[33..33 + fi_len];
        let su_start = 33 + fi_len + usize::from(fi_len.is_multiple_of(2));
        let su = &rec[su_start..];

        if fi == [0x00] {
            assert_eq!(flags & 0x02, 0x02);
            assert!(su.len() >= 25 && &su[0..2] == b"SP" && su[4] == 0xBE && su[5] == 0xEF);
            assert_eq!(&su[7..9], b"ER");
            assert_eq!(su[9], 18);
            assert_eq!(su[10], 1);
            assert_eq!(su[11], 10);
            assert_eq!(&su[15..25], b"IEEE_P1282");
            saw_sp = true;
        } else if fi != [0x01] {
            assert_eq!(&su[0..2], b"NM");
            let nm_len = su[2] as usize;
            let name = std::str::from_utf8(&su[5..nm_len]).unwrap().to_string();
            let payload_off = lba * SECTOR_SIZE;
            extracted.push((name, iso[payload_off..payload_off + size].to_vec()));
        }
        off += len;
    }

    assert!(saw_sp);
    extracted.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(extracted.len(), 2);
    assert_eq!(extracted[0].0, "meta-data");
    assert_eq!(extracted[0].1.as_slice(), meta);
    assert_eq!(extracted[1].0, "user-data");
    assert_eq!(extracted[1].1.as_slice(), user);
}

#[test]
fn rejects_invalid_volume_id_or_entry_names() {
    assert!(build_nocloud_iso("", &[("meta-data", b"x")]).is_err());
    assert!(build_nocloud_iso("cidata", &[("bad/name", b"x")]).is_err());
    assert!(build_nocloud_iso("cidata", &[("", b"x")]).is_err());
}
