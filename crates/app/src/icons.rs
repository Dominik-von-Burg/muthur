//! The icons of the providers, found by the provider's id. They are the pictures the providers declare (`Provider::icon`): nothing
//! here or in a view knows one of them.
use crate::theme::{optical_drop, Pal, META};
use eframe::egui::{self, vec2, Color32, ColorImage, FontId, Id, Rect, Response, Sense, TextureHandle, TextureOptions, Ui};
use mu_core::adapters;
use mu_core::provider::Icon;

/// Beside small text, and beside a title or a button's text.
pub const SMALL: f32 = 12.0;
pub const NORMAL: f32 = 15.0;

/// The picture in exactly `px` pixels: at this size a graphics card's own scaling is blurred or jagged.
fn scaled(icon: Icon, px: u32) -> Option<ColorImage> {
    let mut img = image::load_from_memory_with_format(icon.png, image::ImageFormat::Png).ok()?.to_rgba8();
    // what is transparent has a colour too, which must not run into the edge
    for p in img.pixels_mut() {
        let a = u16::from(p[3]);
        (0..3).for_each(|i| p[i] = (u16::from(p[i]) * a / 255) as u8);
    }
    let img = image::imageops::resize(&img, px, px, image::imageops::FilterType::Triangle);
    Some(ColorImage::from_rgba_premultiplied([px as usize; 2], &img))
}

/// The picture of provider `id` for `size` points, and the colour it is drawn in where its text has `color`.
fn texture(ctx: &egui::Context, id: &str, size: f32, color: Color32) -> Option<(TextureHandle, Color32)> {
    let icon = adapters::provider(id)?.provider().icon();
    let px = (size * ctx.pixels_per_point()).round().max(1.0) as u32;
    let key = Id::unique(("provider-icon", id, px));
    let held = ctx.data(|d| d.get_temp::<TextureHandle>(key));
    let texture = held.or_else(|| {
        let t = ctx.load_texture(format!("provider-icon-{id}-{px}"), scaled(icon, px)?, TextureOptions::LINEAR);
        ctx.data_mut(|d| d.insert_temp(key, t.clone()));
        Some(t)
    })?;
    Some((texture, if icon.tint { color } else { Color32::WHITE.gamma_multiply(f32::from(color.a()) / 255.0) }))
}

/// Draw the icon of provider `id` in the middle of `rect`. An unknown provider has none.
pub fn paint(ui: &Ui, rect: Rect, id: &str, size: f32, color: Color32) {
    if let Some((t, tint)) = texture(ui.ctx(), id, size, color) {
        let painter = ui.painter();
        let at = egui::emath::GuiRounding::round_to_pixels(rect.center() - vec2(size, size) / 2.0, painter.pixels_per_point());
        painter.image(t.id(), Rect::from_min_size(at, vec2(size, size)), Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), tint);
    }
}

/// The icon of provider `id` on the line of the small text beside it; its name shows on hover, after `what` ("Task from"). Nothing
/// for None and for a provider this MUTHUR does not have.
pub fn show(ui: &mut Ui, p: &Pal, id: Option<&str>, size: f32, what: &str) -> Option<Response> {
    let name = adapters::provider(id?)?.provider().name();
    let (rect, r) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Image, true, name));
    paint(ui, rect.translate(vec2(0.0, optical_drop(ui, &FontId::proportional(META)))), id?, size, p.weak);
    Some(r.on_hover_text(format!("{what} {name}").trim_start()))
}

/// A line of `text` size with icons, no higher than its text (a plain `horizontal` has room for a button) and known from the
/// start: an icon that comes before the text is centred on it.
pub fn line<R>(ui: &mut Ui, text: f32, spacing: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = ui.fonts_mut(|f| f.row_height(&FontId::proportional(text)));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = spacing;
            add(ui)
        })
        .inner
    })
    .inner
}

/// The icon of provider `id` inside a button.
pub fn in_button(ctx: &egui::Context, id: Option<&str>, color: Color32) -> Option<egui::Image<'static>> {
    let (t, tint) = texture(ctx, id?, NORMAL, color)?;
    // the button does not own the texture; the context keeps it (`texture`)
    Some(egui::Image::from_texture((t.id(), vec2(NORMAL, NORMAL))).tint(tint))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The colour of the text is multiplied into such an icon: a black one would stay black, and be gone in the dark theme.
    #[test]
    fn an_icon_that_takes_the_colour_of_its_text_is_white() {
        crate::install_adapters();
        for p in adapters::providers().map(|r| r.provider()).filter(|p| p.icon().tint) {
            let img = image::load_from_memory_with_format(p.icon().png, image::ImageFormat::Png).unwrap().to_rgba8();
            assert!(img.pixels().any(|x| x[3] == 255) && img.pixels().filter(|x| x[3] > 0).all(|x| x.0[..3] == [255; 3]), "{}", p.name());
        }
    }

    #[test]
    fn every_provider_has_a_picture_that_shows_and_an_unknown_one_takes_no_room() {
        crate::install_adapters();
        for r in adapters::providers() {
            let img = scaled(r.provider().icon(), 18).unwrap_or_else(|| panic!("{} has no usable icon", r.provider().id()));
            assert_eq!(img.size, [18, 18]);
            assert!(img.pixels.iter().any(|p| p.a() > 200) && img.pixels.iter().any(|p| p.a() < 50), "{}", r.provider().id());
        }
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = Pal::get(false);
            for id in [None, Some("nobody")] {
                assert!(show(ui, &p, id, SMALL, "").is_none() && in_button(ui.ctx(), id, p.text).is_none());
            }
            let first = adapters::providers().next().unwrap().provider().id();
            assert_eq!(show(ui, &p, Some(first), SMALL, "").unwrap().rect.size(), vec2(SMALL, SMALL));
        }).drop_without_applying_deltas();
    }
}
