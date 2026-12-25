// Effective display transport and requested policy are intentionally separate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HdrStatus {
    #[default]
    Unsupported,
    Off,
    Requested,
    Active,
    Reverted,
    Failed,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HdrOutputState {
    pub supported: bool,
    pub requested: bool,
    pub active: bool,
    pub status: HdrStatus,
    pub detail: String,
    pub reference_white: i32,
    pub peak_luminance: i32,
    /// Depth of the committed render framebuffer, NOT measured wire/link depth.
    pub scanout_bits_per_channel: i32,
}
impl Default for HdrOutputState {
    fn default() -> Self {
        Self {
            supported: false,
            requested: false,
            active: false,
            status: HdrStatus::Unsupported,
            detail: String::new(),
            reference_white: 203,
            peak_luminance: 0,
            scanout_bits_per_channel: 0,
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HdrRequestResult {
    pub accepted: bool,
    pub state: HdrOutputState,
}
