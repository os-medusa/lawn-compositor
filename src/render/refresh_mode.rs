/// Actual refresh timing of an acknowledged output route or frame.
/// A requested mode and a capable connector do not establish Variable.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RefreshMode {
    #[default]
    Fixed,
    Variable,
}
