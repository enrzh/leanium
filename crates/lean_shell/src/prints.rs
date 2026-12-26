//! A PDF file for the printer. It may come from the process of a page, so it is only read where
//! all of them are: behind the fence of `leanium-decode`. What comes from there are pictures.

use lean_decode::papers::{Paper, Refused};
use lean_sys::{papers::Cut, PageVec};

/// The sheets of a file.
pub struct Prints(Paper);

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
        let paper = Paper::open(bytes.into()).map_err(|refused| why(refused).to_owned())?;
        if paper.sizes().is_empty() { Err("It has no pages".into()) } else { Ok(Prints(paper)) }
    }

    /// The size of each sheet, in points.
    pub fn sizes(&self) -> &[(f32, f32)] {
        self.0.sizes()
    }

    /// A sheet, counted from 0, with so many pixels: premultiplied RGBA from the top. Waits for
    /// that. `None` if it cannot be drawn.
    pub fn draw(&self, sheet: usize, size: (u32, u32)) -> Option<PageVec<u8>> {
        let cut = Cut { page: (size.0 as f32, size.1 as f32), corner: (0.0, 0.0), size };
        self.0.draw(u32::try_from(sheet).ok()?, &cut)
    }
}
