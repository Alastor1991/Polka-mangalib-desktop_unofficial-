//! Переносит цвета ядра и выбор оформления в окно.

use polka_core::config::{Config, Look};
use polka_core::palette::{self, Rgb};
use slint::{Color, ComponentHandle};

use super::{App, AppWindow, Scheme, Theme};

impl From<Look> for super::Look {
    fn from(look: Look) -> Self {
        match look {
            Look::Expressive => Self::Expressive,
            Look::Screentone => Self::Screentone,
            Look::Site => Self::Site,
        }
    }
}

pub(super) fn init(ui: &AppWindow, config: &Config) {
    let look = match std::env::var("POLKA_DEV_LOOK").as_deref() {
        Ok("expressive") => Look::Expressive,
        Ok("screentone") => Look::Screentone,
        Ok("site") => Look::Site,
        _ => config.look,
    };
    let dark = match std::env::var("POLKA_DEV_DARK").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => config.dark_theme,
    };
    let theme = ui.global::<Theme>();
    theme.set_look(look.into());
    theme.set_dark(dark);
}

impl From<palette::Scheme> for Scheme {
    fn from(s: palette::Scheme) -> Self {
        let color = |v: Rgb| Color::from_rgb_u8(v.r, v.g, v.b);
        Self {
            primary: color(s.primary),
            on_primary: color(s.on_primary),
            primary_container: color(s.primary_container),
            on_primary_container: color(s.on_primary_container),
            secondary_container: color(s.secondary_container),
            on_secondary_container: color(s.on_secondary_container),
            tertiary: color(s.tertiary),
            on_tertiary: color(s.on_tertiary),
            surface: color(s.surface),
            surface_container_low: color(s.surface_container_low),
            surface_container: color(s.surface_container),
            surface_container_high: color(s.surface_container_high),
            surface_container_highest: color(s.surface_container_highest),
            on_surface: color(s.on_surface),
            on_surface_variant: color(s.on_surface_variant),
            outline: color(s.outline),
            outline_variant: color(s.outline_variant),
        }
    }
}

impl App {
    pub fn set_theme_seed(&mut self, seed: Rgb) {
        self.theme_seed = seed;
        let theme = self.ui.global::<Theme>();
        theme.set_scheme(palette::scheme(seed, theme.get_dark()).into());
    }
}
