//! The frame the player sees, as an image. The capability layer takes it at
//! the next frame the main thread presents and encodes it on a thread of its
//! own, so the answer comes at a later safe point.
use super::{Outcome, Poll, Wait};
use eu4_harmony_core_render::screenshot::{self as layer, Shot};
use eu4_harmony_remote::{
    screenshot::{Screenshot, ScreenshotAnswer, ScreenshotRequest},
    Answer, Binary, Response,
};
use std::sync::Arc;

fn take_screenshot(caller: crate::game::Caller, percent: u32) -> crate::game::GResult<Arc<Shot>> {
    layer::screenshot(matches!(caller, crate::game::Caller::Remote(_)), percent).map_err(Into::into)
}

layer! {
    /// Asks for the next frame at `percent` of its size.
    fn screenshot(percent: u32) -> Arc<Shot> = caller take_screenshot;
}

pub fn run(request: ScreenshotRequest, game: &mut (impl Layer + ?Sized)) -> Outcome {
    let ScreenshotRequest::Take { scale } = request;
    match game.screenshot(scale.unwrap_or(100)) {
        Ok(shot) => {
            let mut taking = Taking(shot);
            match taking.answer() {
                Some(response) => Outcome::Done(response),
                None => Outcome::Later(Box::new(taking)),
            }
        }
        Err(fail) => Outcome::Done(Err(fail.into())),
    }
}

/// A screenshot on its way. Dropped, it is given up.
struct Taking(Arc<Shot>);

impl Taking {
    fn answer(&mut self) -> Option<Response> {
        let image = self.0.taken()?;
        Some(image.map(|image| {
            Answer::Screenshot(ScreenshotAnswer::Take(Screenshot {
                image: Binary::new("image/png", image.png),
                width: image.width,
                height: image.height,
                frame_width: image.frame_width,
                frame_height: image.frame_height,
            }))
        }))
    }
}

impl Wait for Taking {
    fn poll(&mut self, _: &mut Poll<'_>) -> Option<Response> {
        self.answer()
    }
}
