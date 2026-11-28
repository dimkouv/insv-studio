//! Colour filters ("looks"): a small parametric grade applied in the view
//! shader, so the viewer previews exactly what sequences export.

/// Parameters of a grade, in gamma-encoded RGB.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Grade {
    /// Stops.
    pub exposure: f32,
    /// S-curve amount; negative flattens.
    pub contrast: f32,
    /// 1 = unchanged, 0 = black & white.
    pub saturation: f32,
    /// Lifted blacks (a matte, filmic look).
    pub fade: f32,
    /// Warm (+) / cool (−) white balance.
    pub temperature: f32,
    /// Magenta (+) / green (−).
    pub tint: f32,
    /// Darkened corners.
    pub vignette: f32,
    /// Colour added to the shadows / highlights (split toning).
    pub shadows: [f32; 3],
    pub highlights: [f32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    None,
    Vivid,
    Warm,
    Cool,
    TealOrange,
    GoldenHour,
    Film,
    Moody,
    Dramatic,
    Vintage,
    BlackWhite,
}

impl Filter {
    pub const ALL: [Filter; 11] = [
        Filter::None,
        Filter::Vivid,
        Filter::Warm,
        Filter::Cool,
        Filter::TealOrange,
        Filter::GoldenHour,
        Filter::Film,
        Filter::Moody,
        Filter::Dramatic,
        Filter::Vintage,
        Filter::BlackWhite,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Filter::None => "None",
            Filter::Vivid => "Vivid",
            Filter::Warm => "Warm",
            Filter::Cool => "Cool",
            Filter::TealOrange => "Teal & Orange",
            Filter::GoldenHour => "Golden Hour",
            Filter::Film => "Film",
            Filter::Moody => "Moody",
            Filter::Dramatic => "Dramatic",
            Filter::Vintage => "Vintage",
            Filter::BlackWhite => "Black & White",
        }
    }

    /// Lower-case name without spaces, for the command line.
    pub fn key(self) -> String {
        self.name().to_ascii_lowercase().replace(" & ", "-").replace(' ', "-")
    }

    pub fn from_key(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.key() == s.to_ascii_lowercase())
    }

    pub fn about(self) -> &'static str {
        match self {
            Filter::None => "The camera's colours, unchanged.",
            Filter::Vivid => "Richer colours and more punch: greener forests, bluer skies. A safe boost for most footage.",
            Filter::Warm => "Warmer white balance with soft golden highlights. Friendly, summery.",
            Filter::Cool => "Cooler, crisp alpine look with clean blue shadows. Great for snow, glaciers and high altitude.",
            Filter::TealOrange => "The blockbuster look: teal shadows and sky, warm skin and sunlit ground.",
            Filter::GoldenHour => "Late-evening sun: warm, slightly brighter, glowing highlights and a soft vignette.",
            Filter::Film => "Analog film: lifted blacks, gentle colours and a hint of warmth.",
            Filter::Moody => "Darker and muted with cool shadows and a vignette. For storms, fog and dusk.",
            Filter::Dramatic => "Strong contrast and deep shadows that make clouds and terrain pop.",
            Filter::Vintage => "Faded, warm, slightly green-tinted print with a vignette, like an old photo.",
            Filter::BlackWhite => "Monochrome with rich contrast and a light vignette.",
        }
    }

    pub fn grade(self) -> Grade {
        let g = Grade { saturation: 1.0, ..Default::default() };
        match self {
            Filter::None => g,
            Filter::Vivid => Grade { exposure: 0.05, contrast: 0.25, saturation: 1.3, ..g },
            Filter::Warm => Grade { temperature: 0.6, contrast: 0.1, saturation: 1.08, highlights: [0.03, 0.012, -0.02], ..g },
            Filter::Cool => Grade { temperature: -0.5, contrast: 0.2, saturation: 1.05, shadows: [-0.01, 0.01, 0.035], ..g },
            Filter::TealOrange => Grade { contrast: 0.22, saturation: 1.1, shadows: [-0.04, 0.02, 0.05], highlights: [0.06, 0.02, -0.04], ..g },
            Filter::GoldenHour => Grade {
                exposure: 0.1,
                temperature: 0.8,
                tint: 0.1,
                contrast: 0.08,
                saturation: 1.1,
                highlights: [0.05, 0.03, -0.02],
                vignette: 0.15,
                ..g
            },
            Filter::Film => Grade { fade: 0.07, contrast: 0.12, saturation: 0.85, temperature: 0.15, shadows: [0.01, 0.0, 0.02], ..g },
            Filter::Moody => {
                Grade { exposure: -0.2, contrast: 0.3, saturation: 0.75, temperature: -0.2, shadows: [0.0, 0.01, 0.03], vignette: 0.35, ..g }
            }
            Filter::Dramatic => Grade { exposure: -0.1, contrast: 0.45, saturation: 1.1, vignette: 0.3, ..g },
            Filter::Vintage => Grade {
                fade: 0.1,
                contrast: -0.1,
                saturation: 0.7,
                temperature: 0.35,
                tint: -0.15,
                shadows: [0.0, 0.02, -0.01],
                highlights: [0.04, 0.03, -0.03],
                vignette: 0.25,
                ..g
            },
            Filter::BlackWhite => Grade { contrast: 0.35, saturation: 0.0, vignette: 0.2, ..g },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip() {
        for f in Filter::ALL {
            assert_eq!(Filter::from_key(&f.key()), Some(f), "{}", f.key());
        }
        assert_eq!(Filter::TealOrange.key(), "teal-orange");
        assert_eq!(Filter::from_key("Golden-Hour"), Some(Filter::GoldenHour));
    }
}
