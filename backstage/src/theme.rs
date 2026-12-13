//! How the interface looks: its colours and its sizes.
//!
//! Sizes are in app pixels at UI scale 1. Under Stage's window fit the UI
//! scale grows them all, so a theme never sizes for a display.

use crate::Color;

/// One kind of widget's colours, by state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WidgetColors {
    pub fill: Color,
    pub fill_hover: Color,
    /// Pressed, being edited, or switched on.
    pub fill_active: Color,
    pub outline: Color,
    pub text: Color,
    pub text_active: Color,
    /// Marks inside the widget: a slider's bar, a check, a chevron.
    pub item: Color,
    /// How much lighter the top is than the bottom, in channel steps:
    /// positive stands out like a button, negative sinks in like a field.
    pub bevel: i32,
}

/// The interface's sizes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    /// A widget row's height.
    pub row: f32,
    /// Space between rows, and between a panel's edge and its rows.
    pub gap: f32,
    /// Space between a widget's edge and its text.
    pub pad: f32,
    pub text_size: f32,
    /// Widgets' corner radius.
    pub radius: f32,
    /// Panels' and areas' corner radius.
    pub panel_radius: f32,
    pub panel_header: f32,
    /// The bar along the top of an area.
    pub area_header: f32,
    /// The space between areas.
    pub area_gap: f32,
    /// A property row's label's share of its width.
    pub label_share: f32,
}

/// Every colour and size the interface draws with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub metrics: Metrics,
    /// Behind the areas, showing in the gaps between them.
    pub background: Color,
    /// An area's body.
    pub region: Color,
    pub area_header: Color,
    /// Behind a strip of tabs down an area's side, darker than the region
    /// so the chosen tab, in the region's colour, joins what it shows.
    pub tab_gutter: Color,
    pub panel: Color,
    pub panel_header: Color,
    /// The outlines round areas and round panels, a screen pixel wide.
    pub area_border: Color,
    pub panel_border: Color,
    pub text: Color,
    /// Labels beside fields, and anything secondary.
    pub text_dim: Color,
    /// Drawn under all text, a pixel down, so it stands off what's behind
    /// it. A clear colour draws none.
    pub text_shadow: Color,
    /// The colour that marks what's chosen or on.
    pub accent: Color,
    pub button: WidgetColors,
    pub toggle: WidgetColors,
    pub number: WidgetColors,
    pub slider: WidgetColors,
    pub text_field: WidgetColors,
    pub menu: WidgetColors,
    pub checkbox: WidgetColors,
    pub tab: WidgetColors,
}

impl Default for Theme {
    fn default() -> Theme {
        Theme::dark()
    }
}

impl Theme {
    /// Neutral greys with one blue accent: dark enough that a game's art
    /// stays the brightest thing on screen.
    pub fn dark() -> Theme {
        let accent = Color::rgb(0x4B7FD1);
        let text = Color::rgb(0xE2E2E4);
        let outline = Color::rgb(0x1C1C1E);
        Theme {
            metrics: Metrics {
                row: 22.0,
                gap: 4.0,
                pad: 7.0,
                text_size: 14.0,
                radius: 4.0,
                panel_radius: 5.0,
                panel_header: 24.0,
                area_header: 26.0,
                area_gap: 2.0,
                label_share: 0.4,
            },
            background: Color::rgb(0x161617),
            region: Color::rgb(0x28282A),
            area_header: Color::rgb(0x303033),
            tab_gutter: Color::rgb(0x1E1E20),
            panel: Color::rgb(0x2F2F32),
            panel_header: Color::rgb(0x343437),
            area_border: Color::rgb(0x3A3A3E),
            panel_border: Color::rgb(0x3C3C40),
            text,
            text_dim: Color::rgb(0xA4A4A9),
            text_shadow: Color(0x0000_0099),
            accent,
            button: WidgetColors {
                fill: Color::rgb(0x4A4A4E),
                fill_hover: Color::rgb(0x56565B),
                fill_active: accent,
                outline,
                text,
                text_active: Color::WHITE,
                item: text,
                bevel: 6,
            },
            toggle: WidgetColors {
                fill: Color::rgb(0x444448),
                fill_hover: Color::rgb(0x505054),
                fill_active: accent,
                outline,
                text,
                text_active: Color::WHITE,
                item: text,
                bevel: 6,
            },
            number: WidgetColors {
                fill: Color::rgb(0x3D3D41),
                fill_hover: Color::rgb(0x47474C),
                fill_active: Color::rgb(0x1F1F21),
                outline,
                text,
                text_active: Color::WHITE,
                item: Color::rgb(0x8C8C92),
                bevel: -3,
            },
            slider: WidgetColors {
                fill: Color::rgb(0x3D3D41),
                fill_hover: Color::rgb(0x47474C),
                fill_active: Color::rgb(0x1F1F21),
                outline,
                text,
                text_active: Color::WHITE,
                item: Color::rgb(0x41679F),
                bevel: -3,
            },
            text_field: WidgetColors {
                fill: Color::rgb(0x222224),
                fill_hover: Color::rgb(0x29292C),
                fill_active: Color::rgb(0x1A1A1B),
                outline,
                text,
                text_active: Color::WHITE,
                item: accent,
                bevel: -2,
            },
            menu: WidgetColors {
                fill: Color::rgb(0x2B2B2E),
                fill_hover: Color::rgb(0x353538),
                fill_active: Color::rgb(0x3E3E42),
                outline,
                text,
                text_active: Color::WHITE,
                item: Color::rgb(0x9A9AA0),
                bevel: 2,
            },
            checkbox: WidgetColors {
                fill: Color::rgb(0x4A4A4E),
                fill_hover: Color::rgb(0x56565B),
                fill_active: accent,
                outline,
                text,
                text_active: Color::WHITE,
                item: Color::WHITE,
                bevel: 5,
            },
            tab: WidgetColors {
                fill: Color::rgb(0x242426),
                fill_hover: Color::rgb(0x2C2C2F),
                // The region's, so the chosen tab and its content are one.
                fill_active: Color::rgb(0x28282A),
                outline,
                text: Color::rgb(0xA4A4A9),
                text_active: text,
                item: accent,
                bevel: 0,
            },
        }
    }
}
