//! GIF controls share the ordinary view, renderer and frame clock.
use super::*;

impl App {
    pub fn animation(&self) -> bool {
        self.load == Load::Idle
            && self
                .photo
                .as_ref()
                .is_some_and(|p| matches!(p.source, Source::Gif { .. }))
    }

    pub fn playing(&self) -> bool {
        self.player.as_ref().is_some_and(|p| !p.paused())
    }

    pub(super) fn toggle_playback(&mut self) {
        if !self.animation() {
            return;
        }
        if let Some(player) = &mut self.player {
            player.pause(!player.paused());
            if player.paused() {
                self.notify(tr("Paused", "已暂停"), 850);
                return;
            }
        } else {
            let Some(path) = self.loader.path() else {
                return;
            };
            match Player::start(self.hwnd, path.to_owned(), self.loader.displayed_stamp()) {
                Ok(player) => self.player = Some(player),
                Err(message) => {
                    self.notify(message, 2000);
                    return;
                }
            }
        }
        self.histogram = false;
        self.meter.clear();
        self.notice = Notice::Quiet;
        self.redraw();
    }

    pub fn deadline(&self) -> Option<Instant> {
        let gif = self.player.as_ref().and_then(Player::deadline);
        match (self.next_frame, gif) {
            (Some(a), Some(b)) => Some(a.min(b)),
            _ => self.next_frame.or(gif),
        }
    }

    pub fn play_ready(&mut self) -> bool {
        let Some(response) = self.player.as_mut().and_then(|p| p.poll(Instant::now())) else {
            return false;
        };
        match response {
            Ok(Some(frame)) => {
                let mut photo = frame.photo;
                if let Some(prior) = &self.photo
                    && prior.canvas_size() != photo.canvas_size()
                {
                    let (w, h) = self.rotation.size(photo.canvas_size());
                    self.view.reset(w, h);
                }
                photo.source = Source::Gif {
                    index: frame.index,
                    count: frame.count,
                };
                self.photo = Some(Arc::new(photo));
                self.generation += 1;
                self.redraw();
            }
            Ok(None) => self.player = None,
            Err(message) => {
                self.player = None;
                self.notify(message, 2200);
            }
        }
        true
    }
}
