//! A PDF file for the printer. It may come from the process of a page, so it is only read where
//! all of them are: behind the fence of `leanium-decode`. What comes from there are pictures.

use lean_decode::papers::{Paper, Refused};
use lean_sys::{papers::Cut, PageVec};

/// The sheets of a file.
pub struct Prints {
    paper: Paper,
    sizes: Vec<(f32, f32)>,
}

// The decoder reports the count but caps its initial list of dimensions.
// A generated PDF uses one paper size and at least 256 bytes per sheet
// including the page, content stream and cross-reference entries.
// Neither its hint nor the decoder count is trusted.
fn sizes(bytes: &[u8], known: &[(f32, f32)], count: usize) -> Result<Vec<(f32, f32)>, String> {
    let Some(&first) = known.first() else {
        return Err("It has no pages".into());
    };
    if count <= known.len() {
        return Ok(known.to_vec());
    }
    if !bytes.starts_with(crate::pdf::HEADER)
        || count > bytes.len() / 256
        || known.iter().any(|&s| s != first)
    {
        return Err("Cannot determine the size of every sheet".into());
    }
    Ok(vec![first; count])
}

impl Prints {
    /// Opens a file. Waits for that, some seconds at most.
    ///
    /// # Errors
    ///
    /// Says in words why it cannot be printed.
    pub fn open(bytes: Vec<u8>) -> Result<Prints, String> {
        let why = |refused| match refused {
            Refused::Locked => "It wants a password",
            Refused::Damaged => "It is damaged",
            Refused::Large => "It is too large",
            Refused::Lost | Refused::Busy => "It cannot be read now",
        };
        let bytes: std::sync::Arc<[u8]> = bytes.into();
        let paper = Paper::open(bytes.clone()).map_err(|refused| why(refused).to_owned())?;
        let sizes = sizes(&bytes, paper.sizes(), paper.count() as usize)?;
        Ok(Prints { paper, sizes })
    }

    /// The size of each sheet, in points.
    pub fn sizes(&self) -> &[(f32, f32)] {
        &self.sizes
    }

    /// A sheet, counted from 0, with so many pixels: premultiplied RGBA from the top. Waits for
    /// that. `None` if it cannot be drawn.
    pub fn draw(&self, sheet: usize, size: (u32, u32)) -> Option<PageVec<u8>> {
        let cut = Cut {
            page: (size.0 as f32, size.1 as f32),
            corner: (0.0, 0.0),
            size,
        };
        self.paper.draw(u32::try_from(sheet).ok()?, &cut)
    }
}

#[test]
fn print_uniform_sheets_beyond_the_decoder_message() {
    let count = lean_ipc::media::MAX_SHEETS + 1;
    let mut bytes = crate::pdf::HEADER.to_vec();
    let known = [(595., 842.)];
    assert!(sizes(&bytes, &known, count).is_err());
    bytes.resize(256 * count, 0);
    assert_eq!(sizes(&bytes, &known, count).unwrap().len(), count);
    assert!(sizes(&bytes, &known, usize::MAX).is_err());
}
