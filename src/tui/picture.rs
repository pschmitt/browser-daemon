use image::DynamicImage;
use terminal_graphics::raster::Raster;

use super::*;

pub(super) struct Picture {
    source: DynamicImage,
    protocol: Option<StatefulProtocol>,
    kitty: Raster,
}

impl Picture {
    pub(super) fn new(source: DynamicImage) -> Self {
        Self {
            source,
            protocol: None,
            kitty: Raster::default(),
        }
    }

    pub(super) fn invalidate_protocol(&mut self, keep_kitty: bool) {
        self.protocol = None;
        if !keep_kitty {
            self.kitty.clear();
        }
    }

    pub(super) fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        picker: Option<&Picker>,
        generation: u64,
    ) {
        let Some(picker) = picker else { return };
        let area = area.intersection(frame.area());
        if picker.protocol_type() != ProtocolType::Kitty {
            let protocol = self
                .protocol
                .get_or_insert_with(|| fallback(picker, self.source.clone()));
            frame.render_stateful_widget(
                StatefulImage::default().resize(Resize::Fit(None)),
                area,
                protocol,
            );
            return;
        }
        let cell = picker.font_size();
        self.kitty.render(
            &self.source,
            (area.width, area.height),
            (cell.width, cell.height),
            generation,
            |col, row, glyph, (red, green, blue)| {
                if let Some(cell) = frame.buffer_mut().cell_mut((area.x + col, area.y + row)) {
                    cell.set_symbol(glyph).set_fg(Color::Rgb(red, green, blue));
                }
            },
        );
    }
}

fn fallback(picker: &Picker, source: DynamicImage) -> StatefulProtocol {
    use ratatui_image::picker::ProtocolType;
    use ratatui_image::protocol::{sixel::Sixel, StatefulProtocolType};

    if picker.protocol_type() == ProtocolType::Sixel && std::env::var_os("TMUX").is_some() {
        StatefulProtocol::new(
            source,
            picker.font_size(),
            None,
            StatefulProtocolType::Sixel(Sixel::default()),
        )
    } else {
        picker.new_resize_protocol(source)
    }
}
