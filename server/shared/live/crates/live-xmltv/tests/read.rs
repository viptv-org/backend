#![allow(clippy::unwrap_used)]

use chrono::{TimeZone, Utc};
use live_xmltv::{GuideChannel, Item, Window, from_reader};

const GUIDE: &[u8] = include_bytes!("fixtures/guide.xml");

fn items(it: impl Iterator<Item = Result<Item, live_xmltv::Error>>) -> Vec<Item> {
    it.collect::<Result<_, _>>().unwrap()
}

#[test]
fn reads_channels_with_names_and_icon() {
    let channels: Vec<GuideChannel> = items(from_reader(GUIDE))
        .into_iter()
        .filter_map(|i| match i {
            Item::Channel(c) => Some(c),
            Item::Programme(_) => None,
        })
        .collect();
    assert_eq!(channels.len(), 3);
    assert_eq!(channels[0].id, "NewsChannel.us");
    assert_eq!(channels[0].names, ["News Channel", "News Channel HD"]);
    assert_eq!(
        channels[0].icon.as_deref(),
        Some("https://example.invalid/news.png")
    );
    assert_eq!(channels[1].names, ["FOX (WXXX-DT1) Springfield, XX"]);
    assert_eq!(
        channels[2],
        GuideChannel {
            id: "Empty.us".into(),
            ..GuideChannel::default()
        }
    );
}

#[test]
fn reads_programme_fields() {
    let Item::Programme(p) = items(from_reader(GUIDE)).swap_remove(3) else {
        panic!("not a programme");
    };
    assert_eq!(p.channel, "NewsChannel.us");
    assert_eq!(p.title, "Morning & Noon");
    assert_eq!(p.sub_title.as_deref(), Some("Part 1"));
    assert_eq!(p.description.as_deref(), Some("Headlines <live>"));
    assert_eq!(p.categories, ["News", "Talk"]);
    assert_eq!(p.episode.as_deref(), Some("S01E05"));
    assert_eq!(p.icon.as_deref(), Some("https://example.invalid/p1.png"));
    assert!(p.new);
    assert_eq!(
        p.start,
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
    );
}

#[test]
fn filters_programmes_by_channel_and_window() {
    let window = Window {
        from: Utc.with_ymd_and_hms(2026, 12, 10, 12, 30, 0).unwrap(),
        to: Utc.with_ymd_and_hms(2026, 12, 11, 0, 0, 0).unwrap(),
    };
    let kept: Vec<_> = items(from_reader(GUIDE).within(window))
        .into_iter()
        .filter_map(|i| match i {
            Item::Programme(p) => Some((p.channel, p.title)),
            Item::Channel(_) => None,
        })
        .collect();
    assert_eq!(
        kept,
        [
            ("NewsChannel.us".to_owned(), "Morning & Noon".to_owned()),
            ("WXXX-DT.us_locals1".to_owned(), "Local Morning".to_owned()),
        ]
    );

    let locals: Vec<_> = items(from_reader(GUIDE).programmes_for(|id| id.ends_with("_locals1")))
        .into_iter()
        .filter(|i| matches!(i, Item::Programme(_)))
        .collect();
    assert_eq!(locals.len(), 1);
}

#[test]
fn ignores_doctype_and_never_expands_declared_entities() {
    let doc = br#"<?xml version="1.0"?><!DOCTYPE tv [<!ENTITY x "boom">]>
        <tv><channel id="a"><display-name>A &x; &#66;</display-name></channel></tv>"#;
    let all = items(from_reader(&doc[..]));
    let [Item::Channel(c)] = all.as_slice() else {
        panic!("{all:?}");
    };
    assert_eq!(c.names, ["A  B"]);
}

#[test]
fn opens_gzip_and_plain_files() {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("live-xmltv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let plain = dir.join("g.xml");
    std::fs::write(&plain, GUIDE).unwrap();
    let gz = dir.join("g.xml.gz");
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(GUIDE).unwrap();
    std::fs::write(&gz, enc.finish().unwrap()).unwrap();
    for path in [plain, gz] {
        let n = live_xmltv::Items::new(live_xmltv::open(&path).unwrap()).count();
        assert_eq!(n, 6, "{}", path.display());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn marks_new_programmes_in_either_form() {
    let xml = br#"<tv><programme channel="a" start="20261210120000 +0000"><title>Old</title></programme>
        <programme channel="a" start="20261210130000 +0000"><title>Fresh</title><new></new></programme></tv>"#;
    let flags: Vec<(String, bool)> = items(from_reader(&xml[..]))
        .into_iter()
        .filter_map(|i| match i {
            Item::Programme(p) => Some((p.title, p.new)),
            Item::Channel(_) => None,
        })
        .collect();
    assert_eq!(
        flags,
        [("Old".to_owned(), false), ("Fresh".to_owned(), true)]
    );
}
