use abootimg_oxide::{Header as StockHeader, HeaderV3, binrw::io::Cursor};
use anyhow::{Context, Result, anyhow, ensure};
use std::fs;
use std::path::Path;

const PAGE: usize = 4096;
const MAGIC: &[u8; 8] = b"ANDROID!";
const V0_HEADER_LEN: usize = 1632;
/// Where a version 0, 1 or 2 header keeps the build the image was made on.
const OS_VERSION_AT: usize = 44;

/// A boot image split into its header, kernel and ramdisk, and, for an image
/// whose header is a version 1 one that carries it, the device tree table the
/// header points at.
pub struct BootImage {
    pub header: Header,
    pub kernel: Vec<u8>,
    pub ramdisk: Vec<u8>,
    pub dtbo: Vec<u8>,
}

/// The header an image opens with: the version 3 or 4 one a phone built from
/// Android 10 on takes, or the version 0, 1 or 2 one a phone whose loader kept
/// the older layout takes.
pub enum Header {
    V3(HeaderV3),
    Legacy(Legacy),
}

/// A version 0, 1 or 2 header, kept as the image holds it so that every field
/// but the sizes Skyward fills in is written back as the stock image had it:
/// the command line, the identifiers, the addresses and the version.
pub struct Legacy {
    raw: Vec<u8>,
    version: u32,
    page: usize,
}

impl Header {
    pub fn header_version(&self) -> u32 {
        match self {
            Header::V3(h) => h.header_version(),
            Header::Legacy(l) => l.version,
        }
    }

    /// What the image says of the build it was made on, as the version 3
    /// header keeps it.
    pub fn osversionpatch(&self) -> String {
        match self {
            Header::V3(h) => format!("{:?}", h.osversionpatch),
            Header::Legacy(_) => String::new(),
        }
    }

    /// Say the image was made on `year`-`month`. A Samsung phone's key service
    /// refuses a key made under a build newer than the one the recovery it runs
    /// was made on, so a recovery built on top of an older stock one has to
    /// name a build at least as new as the system it is used on, and one named
    /// far enough ahead stays right across the system's own updates.
    pub fn set_os_version(&mut self, year: u32, month: u32) {
        let level = ((year - 2000) << 4) | month;
        match self {
            Header::V3(h) => h.osversionpatch = abootimg_oxide::OsVersionPatch(level),
            Header::Legacy(l) => l.set_u32(OS_VERSION_AT, level),
        }
    }
}

impl Legacy {
    fn set_u32(&mut self, at: usize, value: u32) {
        self.raw[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn set_u64(&mut self, at: usize, value: u64) {
        self.raw[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

}

fn section(bytes: &[u8], at: usize, len: u32, what: &str) -> Result<Vec<u8>> {
    let end = at + len as usize;
    bytes
        .get(at..end)
        .map(<[u8]>::to_vec)
        .ok_or_else(|| anyhow!("{what} runs past the end of the image"))
}

fn legacy_len(version: u32) -> usize {
    match version {
        0 => V0_HEADER_LEN,
        _ => V0_HEADER_LEN + 16,
    }
}

fn align(at: usize, page: usize) -> usize {
    at.div_ceil(page) * page
}

impl BootImage {
    pub fn read(path: &Path) -> Result<Self> {
        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        BootImage::parse(&bytes).with_context(|| format!("read {}", path.display()))
    }

    /// The image `bytes` hold, as a partition holds it: the image, then
    /// whatever fills the partition after it.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        match StockHeader::parse(&mut Cursor::new(bytes)).context("header")? {
            StockHeader::V3(header) => {
                let kernel = section(
                    bytes,
                    HeaderV3::kernel_position(),
                    header.kernel_size,
                    "kernel",
                )?;
                let ramdisk = section(
                    bytes,
                    header.ramdisk_position(),
                    header.ramdisk_size,
                    "ramdisk",
                )?;
                Ok(BootImage {
                    header: Header::V3(header),
                    kernel,
                    ramdisk,
                    dtbo: Vec::new(),
                })
            }
            StockHeader::V0(header) => BootImage::parse_legacy(bytes, header.header_version()),
        }
    }

    /// An image with a version 0, 1 or 2 header: one page of header, then the
    /// kernel, the ramdisk, the second stage and the device tree table, each
    /// on pages of the header's own size.
    fn parse_legacy(bytes: &[u8], version: u32) -> Result<Self> {
        ensure!(
            bytes.len() >= V0_HEADER_LEN,
            "the image is shorter than a version 0 header"
        );
        ensure!(
            &bytes[..8] == MAGIC,
            "the image does not open with ANDROID!"
        );
        let kernel_size = u32::from_le_bytes(bytes[8..12].try_into().expect("a field"));
        let ramdisk_size = u32::from_le_bytes(bytes[16..20].try_into().expect("a field"));
        let second_size = u32::from_le_bytes(bytes[24..28].try_into().expect("a field"));
        let page = u32::from_le_bytes(bytes[36..40].try_into().expect("a field")) as usize;
        ensure!(
            page.is_power_of_two() && (512..=65536).contains(&page),
            "the header names a page of {page} bytes, which is not a page"
        );
        ensure!(
            version <= 1,
            "the header is a version {version} one, which carries a device tree blob Skyward cannot fill in"
        );
        let header = Legacy {
            raw: bytes[..legacy_len(version)].to_vec(),
            version,
            page,
        };
        ensure!(
            second_size == 0,
            "the image carries a second stage of {second_size} bytes, which Skyward cannot fill in"
        );
        let kernel_at = page;
        let ramdisk_at = align(kernel_at + kernel_size as usize, page);
        let second_at = align(ramdisk_at + ramdisk_size as usize, page);
        let kernel = section(bytes, kernel_at, kernel_size, "kernel")?;
        let ramdisk = section(bytes, ramdisk_at, ramdisk_size, "ramdisk")?;
        let dtbo = if version >= 1 {
            let size = u32::from_le_bytes(bytes[1632..1636].try_into().expect("a field"));
            let at = u64::from_le_bytes(bytes[1636..1644].try_into().expect("a field"));
            if size == 0 {
                Vec::new()
            } else {
                let at = usize::try_from(at).context("device tree table offset")?;
                ensure!(
                    at >= second_at,
                    "the device tree table starts at {at}, in the header"
                );
                section(bytes, at, size, "device tree table")?
            }
        } else {
            Vec::new()
        };
        Ok(BootImage {
            header: Header::Legacy(header),
            kernel,
            ramdisk,
            dtbo,
        })
    }

    /// The image with sizes taken from its parts. A version 4 header keeps its
    /// version but carries no boot signature; unlocked bootloaders do not ask
    /// for one. A version 1 header keeps the page size and the device tree
    /// table the stock image had, so the loader finds them where it looks.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        match &self.header {
            Header::V3(header) => {
                let mut header = header.clone();
                header.kernel_size = u32::try_from(self.kernel.len()).context("kernel size")?;
                header.ramdisk_size = u32::try_from(self.ramdisk.len()).context("ramdisk size")?;
                header.v4_signature_size = header.v4_signature_size.map(|_| 0);
                let mut out = Vec::new();
                StockHeader::V3(header)
                    .write(&mut out)
                    .context("write header")?;
                pad(&mut out, PAGE);
                out.extend_from_slice(&self.kernel);
                pad(&mut out, PAGE);
                out.extend_from_slice(&self.ramdisk);
                pad(&mut out, PAGE);
                Ok(out)
            }
            Header::Legacy(header) => {
                let mut header = Legacy {
                    raw: header.raw.clone(),
                    version: header.version,
                    page: header.page,
                };
                let page = header.page;
                header.set_u32(8, u32::try_from(self.kernel.len()).context("kernel size")?);
                header.set_u32(
                    16,
                    u32::try_from(self.ramdisk.len()).context("ramdisk size")?,
                );
                let mut out = header.raw.clone();
                pad(&mut out, page);
                out.extend_from_slice(&self.kernel);
                pad(&mut out, page);
                out.extend_from_slice(&self.ramdisk);
                pad(&mut out, page);
                let dtbo_at = out.len();
                out.extend_from_slice(&self.dtbo);
                if header.version >= 1 {
                    header.set_u32(
                        1632,
                        u32::try_from(self.dtbo.len()).context("device tree table size")?,
                    );
                    header.set_u64(1636, dtbo_at as u64);
                }
                pad(&mut out, page);
                out[..header.raw.len()].copy_from_slice(&header.raw);
                Ok(out)
            }
        }
    }
}

fn pad(out: &mut Vec<u8>, page: usize) {
    out.resize(out.len().div_ceil(page) * page, 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A version 1 image of the older layout: one 2048-byte page of header,
    /// a kernel, a ramdisk and a device tree table, each on pages of its own.
    fn legacy(kernel: &[u8], ramdisk: &[u8], dtbo: &[u8]) -> Vec<u8> {
        let page = 2048usize;
        let mut header = vec![0u8; 1648];
        header[..8].copy_from_slice(MAGIC);
        header[8..12].copy_from_slice(&(kernel.len() as u32).to_le_bytes());
        header[16..20].copy_from_slice(&(ramdisk.len() as u32).to_le_bytes());
        header[36..40].copy_from_slice(&(page as u32).to_le_bytes());
        header[40..44].copy_from_slice(&1u32.to_le_bytes());
        header[1632..1636].copy_from_slice(&(dtbo.len() as u32).to_le_bytes());
        header[1644..1648].copy_from_slice(&1648u32.to_le_bytes());
        let mut out = header;
        pad(&mut out, page);
        out.extend_from_slice(kernel);
        pad(&mut out, page);
        out.extend_from_slice(ramdisk);
        pad(&mut out, page);
        let at = out.len();
        out.extend_from_slice(dtbo);
        pad(&mut out, page);
        let d = at as u64;
        out[1636..1644].copy_from_slice(&d.to_le_bytes());
        out
    }

    #[test]
    fn a_version_1_image_is_read_and_written_back_where_it_is() {
        let stock = legacy(b"kernel", b"ramdisk", b"table");
        let image = BootImage::parse(&stock).unwrap();
        assert_eq!(image.header.header_version(), 1);
        assert_eq!(image.kernel, b"kernel");
        assert_eq!(image.ramdisk, b"ramdisk");
        assert_eq!(image.dtbo, b"table");
        let back = BootImage::parse(&image.to_bytes().unwrap()).unwrap();
        assert_eq!(back.kernel, b"kernel");
        assert_eq!(back.ramdisk, b"ramdisk");
        assert_eq!(back.dtbo, b"table");
    }

    #[test]
    fn a_longer_ramdisk_moves_the_device_tree_table_with_it() {
        let stock = legacy(b"kernel", b"ramdisk", b"table");
        let mut image = BootImage::parse(&stock).unwrap();
        image.ramdisk = vec![7u8; 5000];
        let bytes = image.to_bytes().unwrap();
        let back = BootImage::parse(&bytes).unwrap();
        assert_eq!(back.header.header_version(), 1);
        assert_eq!(back.ramdisk, vec![7u8; 5000]);
        assert_eq!(back.dtbo, b"table");
        let at = u64::from_le_bytes(bytes[1636..1644].try_into().unwrap()) as usize;
        assert_eq!(&bytes[at..at + 5], b"table");
        assert_eq!(at % 2048, 0, "the table stays on a page of its own");
    }

    #[test]
    fn a_version_4_image_is_still_a_version_4_image() {
        let header = HeaderV3 {
            kernel_size: 0,
            ramdisk_size: 3,
            osversionpatch: abootimg_oxide::OsVersionPatch(0),
            cmdline: Box::new([0; 1536]),
            v4_signature_size: Some(0),
        };
        let image = BootImage {
            header: Header::V3(header),
            kernel: Vec::new(),
            ramdisk: b"ram".to_vec(),
            dtbo: Vec::new(),
        };
        let back = BootImage::parse(&image.to_bytes().unwrap()).unwrap();
        assert_eq!(back.header.header_version(), 4);
        assert_eq!(back.ramdisk, b"ram");
    }
}
