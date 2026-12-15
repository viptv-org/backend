use url::Url;
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(super) struct Image {
    pub folder: String,
    pub asset: String,
}
pub(super) const MAX_WIDTH: u32 = 3840;
impl Image {
    pub fn clearlogo(id: &str) -> Option<Self> {
        let digits = id.strip_prefix("tt")?;
        if digits.is_empty() || digits.len() > 16 || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
        Some(Self { folder: "clearlogo".into(), asset: id.into() })
    }
    pub fn parts(folder: &str, asset: &str) -> Option<Self> {
        if asset.len() > 160 || !matches!(folder, "posters" | "fanart" | "episodes") {
            return None;
        }
        let (stem, extension) = asset.rsplit_once('.')?;
        if !matches!(extension, "webp" | "jpg" | "png" | "gif") {
            return None;
        }
        let (path, size) = stem.rsplit_once('_')?;
        if path.is_empty()
            || path.len() > 128
            || path
                .split('/')
                .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return None;
        }
        let valid = match folder {
            "posters" => matches!(size, "s" | "cm" | "c" | "ca" | "m" | "w"),
            "episodes" => matches!(size, "m" | "c" | "w"),
            "fanart" => matches!(size, "w" | "medium" | "mobile" | "s48" | "d"),
            _ => false,
        };
        if !valid || (size == "d" && extension != "jpg") {
            return None;
        }
        let size = if folder == "fanart" && size == "w" {
            "medium"
        } else {
            size
        };
        Some(Self {
            folder: folder.into(),
            asset: format!("{path}_{size}.{extension}"),
        })
    }
    pub fn fitting(self, width: u32) -> Self {
        let Some((stem, extension)) = self.asset.rsplit_once('.') else { return self };
        let Some((path, size)) = stem.rsplit_once('_') else { return self };
        let ladder: &[(&str, u32)] = match self.folder.as_str() {
            "posters" => &[("s", 40), ("cm", 84), ("c", 170), ("ca", 190), ("m", 340)],
            "episodes" => &[("m", 112), ("c", 210), ("w", 600)],
            "fanart" => &[("s48", 48), ("mobile", 960), ("medium", 1920), ("d", 3840)],
            _ => return self,
        };
        let Some(ceiling) = ladder.iter().position(|(name, _)| *name == size) else { return self };
        let chosen = ladder[..=ceiling]
            .iter()
            .find(|(_, w)| *w >= width)
            .unwrap_or(&ladder[ceiling])
            .0;
        Self { folder: self.folder.clone(), asset: format!("{path}_{chosen}.{extension}") }
    }
    pub fn href(href: &str) -> Option<Self> {
        let source = if href.starts_with("/api/images/simkl/") {
            href.strip_prefix("/api/images/simkl/")?.to_owned()
        } else {
            let mut url = Url::parse(href).ok()?;
            if url.scheme() != "https"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return None;
            }
            if url.host_str() == Some("wsrv.nl") {
                let target = url.query_pairs().find(|(k, _)| k == "url")?.1.into_owned();
                url = Url::parse(&target).ok()?;
            }
            if url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none()
            {
                if let Some(path) = url.path().strip_prefix("/api/images/simkl/") {
                    let (folder, asset) = path.split_once('/')?;
                    return Self::parts(folder, asset);
                }
            }
            if url.scheme() != "https"
                || url.host_str() != Some("simkl.in")
                || url.port().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return None;
            }
            url.path().strip_prefix('/')?.into()
        };
        let (folder, asset) = source.split_once('/')?;
        Self::parts(folder, asset)
    }
    pub fn host(&self) -> &'static str {
        if self.folder == "clearlogo" { "images.metahub.space" } else { "simkl.in" }
    }
    pub fn direct(&self) -> String {
        if self.folder == "clearlogo" { return format!("https://images.metahub.space/logo/medium/{}/img", self.asset); }
        format!("https://simkl.in/{}/{}", self.folder, self.asset)
    }
    pub fn proxy(&self) -> String {
        format!("/api/images/simkl/{}/{}", self.folder, self.asset)
    }
}
