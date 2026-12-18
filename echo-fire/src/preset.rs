#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Usd300,
    Usd600,
    Usd1200,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Usd300, Preset::Usd600, Preset::Usd1200];

    pub fn usd(self) -> u64 {
        match self {
            Preset::Usd300 => 300,
            Preset::Usd600 => 600,
            Preset::Usd1200 => 1200,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_presets_are_300_600_1200() {
        assert_eq!(Preset::ALL.map(Preset::usd), [300, 600, 1200]);
    }
}
