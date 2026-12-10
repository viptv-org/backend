mod time;

use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use chrono::{DateTime, Utc};
use flate2::read::GzDecoder;
use quick_xml::events::{BytesStart, Event};

pub use time::parse_time;

const MAX_TEXT: usize = 4096;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GuideChannel {
    pub id: String,
    pub names: Vec<String>,
    pub icon: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuideProgramme {
    pub channel: String,
    pub start: DateTime<Utc>,
    pub stop: Option<DateTime<Utc>>,
    pub title: String,
    pub sub_title: Option<String>,
    pub description: Option<String>,
    pub episode: Option<String>,
    pub categories: Vec<String>,
    pub icon: Option<String>,
    pub new: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Channel(GuideChannel),
    Programme(GuideProgramme),
}

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Xml(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "reading guide: {e}"),
            Self::Xml(e) => write!(f, "malformed XMLTV: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<quick_xml::encoding::EncodingError> for Error {
    fn from(e: quick_xml::encoding::EncodingError) -> Self {
        Self::Xml(e.to_string())
    }
}

impl From<quick_xml::Error> for Error {
    fn from(e: quick_xml::Error) -> Self {
        Self::Xml(e.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

impl Window {
    pub fn contains(&self, programme: &GuideProgramme) -> bool {
        programme.start < self.to && programme.stop.unwrap_or(programme.start) >= self.from
    }
}

pub fn open(path: &Path) -> Result<Box<dyn BufRead>, Error> {
    let mut file = BufReader::new(File::open(path).map_err(Error::Io)?);
    let gzip = file
        .fill_buf()
        .map_err(Error::Io)?
        .starts_with(&[0x1f, 0x8b]);
    Ok(if gzip {
        Box::new(BufReader::new(GzDecoder::new(file)))
    } else {
        Box::new(file)
    })
}

pub fn from_reader<R: Read>(reader: R) -> Items<BufReader<R>> {
    Items::new(BufReader::new(reader))
}

pub struct Items<R: BufRead> {
    reader: quick_xml::Reader<R>,
    buf: Vec<u8>,
    keep: Box<dyn Fn(&str) -> bool>,
    window: Option<Window>,
    done: bool,
}

enum Field {
    Name,
    Title,
    SubTitle,
    Description,
    Episode,
    Category,
}

enum Open {
    Channel(GuideChannel),
    Programme(Box<GuideProgramme>),
    Skipped,
}

impl<R: BufRead> Items<R> {
    pub fn new(reader: R) -> Self {
        let mut reader = quick_xml::Reader::from_reader(reader);
        reader.config_mut().trim_text(false);
        Self {
            reader,
            buf: Vec::new(),
            keep: Box::new(|_| true),
            window: None,
            done: false,
        }
    }

    #[must_use]
    pub fn programmes_for(mut self, keep: impl Fn(&str) -> bool + 'static) -> Self {
        self.keep = Box::new(keep);
        self
    }

    #[must_use]
    pub fn within(mut self, window: Window) -> Self {
        self.window = Some(window);
        self
    }

    fn next_item(&mut self) -> Result<Option<Item>, Error> {
        let mut open: Option<Open> = None;
        let mut field: Option<Field> = None;
        let mut text = String::new();
        loop {
            self.buf.clear();
            let event = self.reader.read_event_into(&mut self.buf)?;
            match event {
                Event::Eof => return Ok(None),
                Event::Start(e) => match (&mut open, e.local_name().as_ref()) {
                    (None, b"channel") => open = Some(Open::Channel(channel(&e)?)),
                    (None, b"programme") => {
                        open = Some(programme(&e, self.reader.decoder(), &*self.keep)?);
                    }
                    (Some(Open::Channel(_) | Open::Programme(_)), name) => {
                        field = field_for(name, &e)?;
                        text.clear();
                        if name == b"icon" {
                            set_icon(&mut open, &e)?;
                        }
                        if name == b"new" {
                            mark_new(&mut open);
                        }
                    }
                    _ => {}
                },
                Event::Empty(e) => match (&mut open, e.local_name().as_ref()) {
                    (None, b"channel") => return Ok(Some(Item::Channel(channel(&e)?))),
                    (Some(_), b"icon") => set_icon(&mut open, &e)?,
                    (Some(_), b"new") => mark_new(&mut open),
                    _ => {}
                },
                Event::Text(e) if field.is_some() => {
                    push(
                        &mut text,
                        &quick_xml::escape::unescape(&e.decode()?).map_err(xml)?,
                    );
                }
                Event::CData(e) if field.is_some() => push(&mut text, &e.decode()?),
                Event::GeneralRef(e) if field.is_some() => {
                    let c = match e.resolve_char_ref().map_err(xml)? {
                        Some(c) => Some(c),
                        None => match e.decode()?.as_ref() {
                            "amp" => Some('&'),
                            "lt" => Some('<'),
                            "gt" => Some('>'),
                            "quot" => Some('"'),
                            "apos" => Some('\''),
                            _ => None,
                        },
                    };
                    if let Some(c) = c {
                        push(&mut text, c.encode_utf8(&mut [0; 4]));
                    }
                }
                Event::End(e) => match e.local_name().as_ref() {
                    b"channel" | b"programme" => {
                        if let Some(item) = open.take().and_then(|o| finish(o, self.window)) {
                            return Ok(Some(item));
                        }
                    }
                    _ => {
                        if let (Some(f), Some(o)) = (field.take(), open.as_mut()) {
                            store(o, &f, text.trim());
                        }
                    }
                },
                _ => {}
            }
        }
    }
}

impl<R: BufRead> Iterator for Items<R> {
    type Item = Result<Item, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let next = self.next_item().transpose();
        if !matches!(next, Some(Ok(_))) {
            self.done = true;
        }
        next
    }
}

fn programme(
    e: &BytesStart<'_>,
    decoder: quick_xml::encoding::Decoder,
    keep: &dyn Fn(&str) -> bool,
) -> Result<Open, Error> {
    let (mut channel, mut start, mut stop) = (None, None, None);
    for attr in e.attributes() {
        let attr = attr.map_err(xml)?;
        let value = attr
            .decoded_and_normalized_value(quick_xml::XmlVersion::Implicit1_0, decoder)
            .map_err(xml)?;
        match attr.key.as_ref() {
            b"channel" => channel = Some(value.into_owned()),
            b"start" => start = parse_time(&value),
            b"stop" => stop = parse_time(&value),
            _ => {}
        }
    }
    Ok(match (channel, start) {
        (Some(channel), Some(start)) if keep(&channel) => {
            Open::Programme(Box::new(GuideProgramme {
                channel,
                start,
                stop,
                title: String::new(),
                sub_title: None,
                description: None,
                episode: None,
                categories: Vec::new(),
                icon: None,
                new: false,
            }))
        }
        _ => Open::Skipped,
    })
}

fn finish(open: Open, window: Option<Window>) -> Option<Item> {
    match open {
        Open::Channel(c) => Some(Item::Channel(c)),
        Open::Programme(p) if window.is_none_or(|w| w.contains(&p)) => Some(Item::Programme(*p)),
        _ => None,
    }
}

fn xml(e: impl fmt::Display) -> Error {
    Error::Xml(e.to_string())
}

fn push(text: &mut String, more: &str) {
    if text.len() + more.len() <= MAX_TEXT {
        text.push_str(more);
    }
}

fn attribute(e: &BytesStart<'_>, key: &[u8]) -> Result<Option<String>, Error> {
    for attr in e.attributes() {
        let attr = attr.map_err(xml)?;
        if attr.key.as_ref() == key {
            let value = attr
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .map_err(xml)?;
            return Ok(Some(value.trim().to_owned()).filter(|v| !v.is_empty()));
        }
    }
    Ok(None)
}

fn channel(e: &BytesStart<'_>) -> Result<GuideChannel, Error> {
    Ok(GuideChannel {
        id: attribute(e, b"id")?.unwrap_or_default(),
        ..GuideChannel::default()
    })
}

fn field_for(name: &[u8], e: &BytesStart<'_>) -> Result<Option<Field>, Error> {
    Ok(match name {
        b"display-name" => Some(Field::Name),
        b"title" => Some(Field::Title),
        b"sub-title" => Some(Field::SubTitle),
        b"desc" => Some(Field::Description),
        b"category" => Some(Field::Category),
        b"episode-num" => {
            let onscreen = attribute(e, b"system")?.is_none_or(|s| s == "onscreen");
            onscreen.then_some(Field::Episode)
        }
        _ => None,
    })
}

fn set_icon(open: &mut Option<Open>, e: &BytesStart<'_>) -> Result<(), Error> {
    let src = attribute(e, b"src")?;
    match open {
        Some(Open::Channel(c)) if c.icon.is_none() => c.icon = src,
        Some(Open::Programme(p)) if p.icon.is_none() => p.icon = src,
        _ => {}
    }
    Ok(())
}

fn mark_new(open: &mut Option<Open>) {
    if let Some(Open::Programme(p)) = open {
        p.new = true;
    }
}

fn store(open: &mut Open, field: &Field, text: &str) {
    if text.is_empty() {
        return;
    }
    let first = |slot: &mut Option<String>| {
        if slot.is_none() {
            *slot = Some(text.to_owned());
        }
    };
    match (open, field) {
        (Open::Channel(c), Field::Name) => c.names.push(text.to_owned()),
        (Open::Programme(p), Field::Title) if p.title.is_empty() => text.clone_into(&mut p.title),
        (Open::Programme(p), Field::SubTitle) => first(&mut p.sub_title),
        (Open::Programme(p), Field::Description) => first(&mut p.description),
        (Open::Programme(p), Field::Episode) => first(&mut p.episode),
        (Open::Programme(p), Field::Category) => p.categories.push(text.to_owned()),
        _ => {}
    }
}
