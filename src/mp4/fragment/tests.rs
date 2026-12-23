use super::*;
use crate::mp4::probe;
use std::io::{Cursor, ErrorKind};

const SYNC: u32 = 0x0200_0000;
const DELTA: u32 = 0x0101_0000;
const FULL: u32 = 0x1 | 0x100 | 0x200 | 0x400 | 0x800;
const MOOF_BASE: u32 = 0x2_0000;

fn atom(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    boxed(name, body).unwrap()
}

fn words(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|w| w.to_be_bytes()).collect()
}

/// ftyp and an empty-moov with one video track whose trex is [duration, size, flags].
fn init(trex: [u32; 3]) -> Vec<u8> {
    let mut mvhd = vec![0; 100];
    mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let mut tkhd = vec![0; 84];
    tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
    let mut mdhd = vec![0; 24];
    mdhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let mut hdlr = vec![0; 12];
    hdlr[8..12].copy_from_slice(b"vide");
    let mut entry = vec![0; 78];
    entry[24..28].copy_from_slice(&[0x02, 0x80, 0x01, 0x68]);
    let mut stbl = atom(b"stsd", &[words(&[0, 1]), atom(b"avc1", &entry)].concat());
    stbl.extend(atom(b"stts", &words(&[0, 0])));
    stbl.extend(atom(b"stsc", &words(&[0, 0])));
    stbl.extend(atom(b"stsz", &words(&[0, 0, 0])));
    stbl.extend(atom(b"stco", &words(&[0, 0])));
    let minf = atom(b"minf", &atom(b"stbl", &stbl));
    let mdia = [atom(b"mdhd", &mdhd), atom(b"hdlr", &hdlr), minf].concat();
    let trak = [
        atom(b"tkhd", &tkhd),
        atom(b"edts", &atom(b"elst", &[0; 8])),
        atom(b"mdia", &mdia),
    ]
    .concat();
    let trex = atom(b"trex", &words(&[0, 1, 1, trex[0], trex[1], trex[2]]));
    let moov = [
        atom(b"mvhd", &mvhd),
        atom(b"trak", &trak),
        atom(b"mvex", &trex),
    ]
    .concat();
    [atom(b"ftyp", b"iso5\0\0\0\0iso5"), atom(b"moov", &moov)].concat()
}

fn tfhd(id: u32, flags: u32) -> Vec<u8> {
    atom(b"tfhd", &words(&[flags, id]))
}

fn row(duration: u32, size: u32, flags: u32, cts: i32) -> [u32; 4] {
    [duration, size, flags, cts as u32]
}

struct Frag {
    tfhd: Vec<u8>,
    tfdt: Option<u32>,
    trun_flags: u32,
    first: Option<u32>,
    count: u32,
    rows: Vec<u32>,
    data: Vec<u8>,
    delta: i32,
}

fn full(tfhd: Vec<u8>, tfdt: u32, rows: &[[u32; 4]], data: Vec<u8>) -> Frag {
    Frag {
        tfhd,
        tfdt: Some(tfdt),
        trun_flags: FULL,
        first: None,
        count: rows.len() as u32,
        rows: rows.concat(),
        data,
        delta: 0,
    }
}

fn moof_mdat(f: &Frag) -> Vec<u8> {
    let build = |offset: i32| {
        let mut w = vec![(1 << 24) | f.trun_flags, f.count];
        if f.trun_flags & 0x1 != 0 {
            w.push(offset as u32);
        }
        w.extend(f.first);
        w.extend_from_slice(&f.rows);
        let mut traf = f.tfhd.clone();
        if let Some(t) = f.tfdt {
            traf.extend(atom(b"tfdt", &words(&[0, t])));
        }
        traf.extend(atom(b"trun", &words(&w)));
        let moof = [atom(b"mfhd", &words(&[0, 1])), atom(b"traf", &traf)].concat();
        atom(b"moof", &moof)
    };
    let len = build(0).len() as i32;
    let mut out = build(len + 8 + f.delta);
    out.extend(atom(b"mdat", &f.data));
    out
}

fn run(bytes: Vec<u8>) -> io::Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    flatten(Cursor::new(bytes), &mut out)?;
    Ok(out.into_inner())
}

fn find(out: &[u8], name: &[u8; 4]) -> Option<usize> {
    out.windows(4).position(|w| w == name)
}

fn words_of(out: &[u8], name: &[u8; 4]) -> Vec<u32> {
    let p = find(out, name).unwrap();
    let size = u32::from_be_bytes(out[p - 4..p].try_into().unwrap()) as usize;
    out[p + 4..p - 4 + size]
        .chunks(4)
        .map(|c| u32::from_be_bytes(c.try_into().unwrap()))
        .collect()
}

fn two_fragments() -> (Vec<u8>, Vec<u8>, Vec<u8>, usize) {
    let d1: Vec<u8> = (0..20).map(|i| 0x90 + i).collect();
    let d2: Vec<u8> = (0..13).map(|i| 0xB0 + i).collect();
    let f1 = full(
        tfhd(1, MOOF_BASE),
        0,
        &[
            row(40, 10, SYNC, 80),
            row(40, 6, DELTA, 0),
            row(40, 4, DELTA, 40),
        ],
        d1.clone(),
    );
    let f2 = full(
        tfhd(1, MOOF_BASE),
        120,
        &[row(40, 8, SYNC, 0), row(40, 5, DELTA, -40)],
        d2.clone(),
    );
    let mut file = init([0, 0, 0]);
    file.extend(moof_mdat(&f1));
    let first_end = file.len();
    file.extend(moof_mdat(&f2));
    (file, d1, d2, first_end)
}

#[test]
fn flattens_fragments_into_complete_sample_tables() {
    let (file, d1, d2, _) = two_fragments();
    let out = run(file).unwrap();
    assert_eq!(words_of(&out, b"stts"), [0, 1, 5, 40]);
    let negative = (-40i32) as u32;
    assert_eq!(
        words_of(&out, b"ctts"),
        [0x0100_0000, 5, 1, 80, 1, 0, 1, 40, 1, 0, 1, negative]
    );
    assert_eq!(words_of(&out, b"stss"), [0, 2, 1, 4]);
    assert_eq!(words_of(&out, b"stsc"), [0, 2, 1, 3, 1, 2, 2, 1]);
    assert_eq!(words_of(&out, b"stsz"), [0, 0, 5, 10, 6, 4, 8, 5]);
    let stco = words_of(&out, b"stco");
    let (first, second) = (stco[2] as usize, stco[3] as usize);
    assert_eq!(&stco[..2], [0, 2]);
    assert_eq!(second, first + 20);
    assert_eq!(&out[first..first + 20], d1);
    assert_eq!(&out[second..second + 13], d2);
    assert_eq!(out.len(), second + 13);
    assert_eq!(&out[first - 8..first - 4], 41u32.to_be_bytes());
    assert_eq!(words_of(&out, b"mvhd")[4], 200);
    assert_eq!(words_of(&out, b"mdhd")[4], 200);
    assert_eq!(words_of(&out, b"tkhd")[5], 200);
    for gone in [b"mvex", b"moof", b"edts", b"trex"] {
        assert!(find(&out, gone).is_none());
    }
    let info = probe(Cursor::new(out)).unwrap();
    assert_eq!(info.duration_ms, 200);
    assert_eq!(info.tracks[0].codec, "avc1");
    assert_eq!(info.tracks[0].width, Some(640));
}

#[test]
fn uses_trex_defaults_and_first_sample_flags() {
    let mut f = full(tfhd(1, MOOF_BASE), 0, &[], vec![7; 12]);
    f.trun_flags = 0x1 | 0x4;
    f.first = Some(SYNC);
    f.count = 3;
    let mut file = init([40, 4, NON_SYNC]);
    file.extend(moof_mdat(&f));
    let out = run(file).unwrap();
    assert_eq!(words_of(&out, b"stts"), [0, 1, 3, 40]);
    assert_eq!(words_of(&out, b"stsz"), [0, 0, 3, 4, 4, 4]);
    assert_eq!(words_of(&out, b"stss"), [0, 1, 1]);
    assert!(find(&out, b"ctts").is_none());
}

#[test]
fn rejects_truncation_and_missing_fragments() {
    let (file, _, _, first_end) = two_fragments();
    for len in 0..first_end {
        assert!(run(file[..len].to_vec()).is_err(), "accepted {len}");
    }
    assert!(run(init([0, 0, 0])).is_err());
    let mut plain = file.clone();
    let mvex = find(&plain, b"mvex").unwrap();
    plain[mvex..mvex + 4].copy_from_slice(b"free");
    assert!(run(plain).is_err());
}

#[test]
fn rejects_inconsistent_fragments() {
    let rows = [row(40, 4, SYNC, 0)];
    let flatten_with = |edit: &dyn Fn(&mut Frag)| {
        let mut frag = full(tfhd(1, MOOF_BASE), 0, &rows, vec![1; 4]);
        edit(&mut frag);
        let mut file = init([0, 0, 0]);
        file.extend(moof_mdat(&frag));
        run(file)
    };
    assert!(flatten_with(&|_| {}).is_ok());
    type Case<'a> = (&'a str, &'a dyn Fn(&mut Frag));
    let cases: [Case; 6] = [
        ("header is not media", &|f| f.delta = -4),
        ("unknown track", &|f| f.tfhd = tfhd(2, MOOF_BASE)),
        ("timeline gap", &|f| f.tfdt = Some(7)),
        ("missing base", &|f| f.tfhd = tfhd(1, 0)),
        ("data past eof", &|f| f.delta = 1000),
        ("data before file", &|f| f.delta = -1_000_000),
    ];
    for (name, edit) in cases {
        let err = flatten_with(edit).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData, "{name}");
    }
}
