//! AI compute card selection; each model holds its own per-card device, dropped independently on error/loss.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Card {
    Second,
    Editing,
}

impl Card {
    pub fn id(self) -> &'static str {
        match self {
            Card::Second => "second",
            Card::Editing => "editing",
        }
    }

    pub(crate) fn index(self) -> usize {
        match self {
            Card::Second => 0,
            Card::Editing => 1,
        }
    }

    pub fn other(self) -> Card {
        match self {
            Card::Second => Card::Editing,
            Card::Editing => Card::Second,
        }
    }
}

pub const CARDS: [Card; 2] = [Card::Second, Card::Editing];

pub const NO_SECOND_CARD: &str = "there is no second graphics card";
