use crate::color::SrgbaTuple;
pub use crate::hyperlink::Hyperlink;
use crate::{Result, bail, ensure, format_err};
use base64::Engine;
use bitflags::bitflags;
use core::fmt::{Display, Error as FmtError, Formatter, Result as FmtResult};
use core::str;
use core::str::FromStr;
use num_derive::*;
use num_traits::FromPrimitive;
use ordered_float::NotNan;
#[cfg(feature = "std")]
use std::sync::LazyLock;

use crate::allocate::*;

#[derive(Debug, Clone, PartialEq)]
pub enum ColorOrQuery {
    Color(SrgbaTuple),
    Query,
}

impl Display for ColorOrQuery {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        match self {
            ColorOrQuery::Query => write!(f, "?"),
            ColorOrQuery::Color(c) => write!(f, "{}", c.to_x11_16bit_rgb_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum OperatingSystemCommand {
    SetIconNameAndWindowTitle(String),
    SetWindowTitle(String),
    SetWindowTitleSun(String),
    SetIconName(String),
    SetIconNameSun(String),
    SetHyperlink(Option<Hyperlink>),
    ClearSelection(Selection),
    QuerySelection(Selection),
    SetSelection(Selection, String),
    SystemNotification(String),
    ITermProprietary(ITermProprietary),
    FinalTermSemanticPrompt(FinalTermSemanticPrompt),
    ChangeColorNumber(Vec<ChangeColorPair>),
    ChangeDynamicColors(DynamicColorNumber, Vec<ColorOrQuery>),
    ResetDynamicColor(DynamicColorNumber),
    CurrentWorkingDirectory(String),
    ResetColors(Vec<u8>),
    RxvtExtension(Vec<String>),
    ConEmuProgress(Progress),
    ProgramStatus(ProgramStatus),
    ProgramResume(ProgramResume),

    Unspecified(Vec<Vec<u8>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, FromPrimitive)]
#[repr(u8)]
pub enum DynamicColorNumber {
    TextForegroundColor = 10,
    TextBackgroundColor = 11,
    TextCursorColor = 12,
    MouseForegroundColor = 13,
    MouseBackgroundColor = 14,
    TektronixForegroundColor = 15,
    TektronixBackgroundColor = 16,
    HighlightBackgroundColor = 17,
    TektronixCursorColor = 18,
    HighlightForegroundColor = 19,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChangeColorPair {
    pub palette_index: u8,
    pub color: ColorOrQuery,
}

bitflags! {
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection :u16{
    const NONE = 0;
    const CLIPBOARD = 1<<1;
    const PRIMARY=1<<2;
    const SELECT=1<<3;
    const CUT0=1<<4;
    const CUT1=1<<5;
    const CUT2=1<<6;
    const CUT3=1<<7;
    const CUT4=1<<8;
    const CUT5=1<<9;
    const CUT6=1<<10;
    const CUT7=1<<11;
    const CUT8=1<<12;
    const CUT9=1<<13;
}
}

impl Selection {
    fn try_parse(buf: &[u8]) -> Result<Selection> {
        if buf == b"" {
            Ok(Selection::SELECT | Selection::CUT0)
        } else {
            let mut s = Selection::NONE;
            for c in buf {
                s |= match c {
                    b'c' => Selection::CLIPBOARD,
                    b'p' => Selection::PRIMARY,
                    b's' => Selection::SELECT,
                    b'0' => Selection::CUT0,
                    b'1' => Selection::CUT1,
                    b'2' => Selection::CUT2,
                    b'3' => Selection::CUT3,
                    b'4' => Selection::CUT4,
                    b'5' => Selection::CUT5,
                    b'6' => Selection::CUT6,
                    b'7' => Selection::CUT7,
                    b'8' => Selection::CUT8,
                    b'9' => Selection::CUT9,
                    _ => bail!("invalid selection {:?}", buf),
                }
            }
            Ok(s)
        }
    }
}

impl Display for Selection {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        macro_rules! item {
            ($variant:ident, $s:expr) => {
                if (*self & Selection::$variant) != Selection::NONE {
                    write!(f, $s)?;
                }
            };
        }

        item!(CLIPBOARD, "c");
        item!(PRIMARY, "p");
        item!(SELECT, "s");
        item!(CUT0, "0");
        item!(CUT1, "1");
        item!(CUT2, "2");
        item!(CUT3, "3");
        item!(CUT4, "4");
        item!(CUT5, "5");
        item!(CUT6, "6");
        item!(CUT7, "7");
        item!(CUT8, "8");
        item!(CUT9, "9");
        Ok(())
    }
}

impl OperatingSystemCommand {
    pub fn parse(osc: &[&[u8]]) -> Self {
        Self::internal_parse(osc).unwrap_or_else(|err| {
            let mut vec = Vec::new();
            for slice in osc {
                vec.push(slice.to_vec());
            }
            log::trace!(
                "OSC internal parse err: {}, track as Unspecified {:?}",
                err,
                vec
            );
            OperatingSystemCommand::Unspecified(vec)
        })
    }

    fn parse_selection(osc: &[&[u8]]) -> Result<Self> {
        if osc.len() == 2 {
            Selection::try_parse(osc[1]).map(OperatingSystemCommand::ClearSelection)
        } else if osc.len() == 3 && osc[2] == b"?" {
            Selection::try_parse(osc[1]).map(OperatingSystemCommand::QuerySelection)
        } else if osc.len() == 3 {
            let sel = Selection::try_parse(osc[1])?;
            let bytes = base64_decode(osc[2])?;
            let s = String::from_utf8(bytes)?;
            Ok(OperatingSystemCommand::SetSelection(sel, s))
        } else {
            bail!("unhandled OSC 52: {:?}", osc);
        }
    }

    fn parse_reset_colors(osc: &[&[u8]]) -> Result<Self> {
        let mut colors = vec![];
        let mut iter = osc.iter();
        iter.next(); // skip the command word that we already know is present

        while let Some(index) = iter.next() {
            if index.is_empty() {
                continue;
            }
            let index: u8 = str::from_utf8(index)?.parse()?;
            colors.push(index);
        }

        Ok(OperatingSystemCommand::ResetColors(colors))
    }

    fn parse_change_color_number(osc: &[&[u8]]) -> Result<Self> {
        let mut pairs = vec![];
        let mut iter = osc.iter();
        iter.next(); // skip the command word that we already know is present

        while let (Some(index), Some(spec)) = (iter.next(), iter.next()) {
            let index: u8 = str::from_utf8(index)?.parse()?;
            let spec = str::from_utf8(spec)?;
            let spec = if spec == "?" {
                ColorOrQuery::Query
            } else {
                ColorOrQuery::Color(
                    SrgbaTuple::from_str(spec)
                        .map_err(|()| format!("invalid color spec {:?}", spec))?,
                )
            };

            pairs.push(ChangeColorPair {
                palette_index: index,
                color: spec,
            });
        }

        Ok(OperatingSystemCommand::ChangeColorNumber(pairs))
    }

    fn parse_reset_dynamic_color_number(idx: u8) -> Result<Self> {
        let which_color: DynamicColorNumber = FromPrimitive::from_u8(idx)
            .ok_or_else(|| format!("osc code is not a valid DynamicColorNumber!?"))?;

        Ok(OperatingSystemCommand::ResetDynamicColor(which_color))
    }

    fn parse_change_dynamic_color_number(idx: u8, osc: &[&[u8]]) -> Result<Self> {
        let which_color: DynamicColorNumber = FromPrimitive::from_u8(idx)
            .ok_or_else(|| format!("osc code is not a valid DynamicColorNumber!?"))?;
        let mut colors = vec![];
        for spec in osc.iter().skip(1) {
            if spec == b"?" {
                colors.push(ColorOrQuery::Query);
            } else {
                let spec = str::from_utf8(spec)?;
                colors.push(ColorOrQuery::Color(
                    SrgbaTuple::from_str(spec)
                        .map_err(|()| format!("invalid color spec {:?}", spec))?,
                ));
            }
        }

        Ok(OperatingSystemCommand::ChangeDynamicColors(
            which_color,
            colors,
        ))
    }

    fn internal_parse(osc: &[&[u8]]) -> Result<Self> {
        ensure!(!osc.is_empty(), "no params");
        let p1str = String::from_utf8_lossy(osc[0]);

        if p1str.is_empty() {
            bail!("zero length osc");
        }

        // Ugh, this is to handle "OSC ltitle" which is a legacyish
        // OSC for encoding a window title change request.  These days
        // OSC 2 is preferred for this purpose, but we need to support
        // generating and parsing the legacy form because it is the
        // response for the CSI ReportWindowTitle.
        // So, for non-numeric OSCs, we look up the prefix and use that.
        // This only works if the non-numeric OSC code has length == 1.
        let osc_code = if !p1str.chars().nth(0).unwrap().is_ascii_digit() && osc.len() == 1 {
            let mut p1 = String::new();
            p1.push(p1str.chars().nth(0).unwrap());
            OperatingSystemCommandCode::from_code(&p1)
        } else {
            OperatingSystemCommandCode::from_code(&p1str)
        }
        .ok_or_else(|| format!("unknown code"))?;

        macro_rules! single_string {
            ($variant:ident) => {{
                if osc.len() != 2 {
                    bail!("wrong param count");
                }
                let s = String::from_utf8(osc[1].to_vec())?;
                Ok(OperatingSystemCommand::$variant(s))
            }};
        }

        macro_rules! single_title_string {
            ($variant:ident) => {{
                if osc.len() < 2 {
                    bail!("wrong param count");
                }
                let mut s = String::from_utf8(osc[1].to_vec())?;
                for i in 2..osc.len() {
                    s = [s, String::from_utf8(osc[i].to_vec())?].join(";");
                }

                Ok(OperatingSystemCommand::$variant(s))
            }};
        }

        use self::OperatingSystemCommandCode::*;
        match osc_code {
            SetIconNameAndWindowTitle => single_title_string!(SetIconNameAndWindowTitle),
            SetWindowTitle => single_title_string!(SetWindowTitle),
            SetWindowTitleSun => Ok(OperatingSystemCommand::SetWindowTitleSun(
                p1str[1..].to_owned(),
            )),

            SetIconName => single_title_string!(SetIconName),
            SetIconNameSun => Ok(OperatingSystemCommand::SetIconNameSun(
                p1str[1..].to_owned(),
            )),
            SetHyperlink => Ok(OperatingSystemCommand::SetHyperlink(Hyperlink::parse(osc)?)),
            ManipulateSelectionData => Self::parse_selection(osc),
            SystemNotification => {
                if osc.len() >= 3 && osc[1] == b"4" {
                    fn get_pct(v: &&[u8]) -> u8 {
                        let number = str::from_utf8(v).unwrap_or("0");
                        number.parse::<u8>().unwrap_or(0).max(0).min(100)
                    }
                    match osc[2] {
                        b"0" => return Ok(OperatingSystemCommand::ConEmuProgress(Progress::None)),
                        b"1" => {
                            let pct = osc.get(3).map(get_pct).unwrap_or(0);
                            return Ok(OperatingSystemCommand::ConEmuProgress(
                                Progress::SetPercentage(pct),
                            ));
                        }
                        b"2" => {
                            let pct = osc.get(3).map(get_pct).unwrap_or(0);
                            return Ok(OperatingSystemCommand::ConEmuProgress(Progress::SetError(
                                pct,
                            )));
                        }
                        b"3" => {
                            return Ok(OperatingSystemCommand::ConEmuProgress(
                                Progress::SetIndeterminate,
                            ));
                        }
                        b"4" => {
                            return Ok(OperatingSystemCommand::ConEmuProgress(Progress::Paused));
                        }
                        _ => {}
                    }
                }
                if osc.len() < 2 {
                    bail!("wrong param count");
                }
                // `9;<number>;...` is a ConEmu command (9;9 reports the cwd),
                // not a message.
                if osc.len() > 2 && !osc[1].is_empty() && osc[1].iter().all(u8::is_ascii_digit) {
                    bail!("unsupported ConEmu OSC 9 command");
                }
                // Everything after `9;` is the message, semicolons included.
                let body = osc[1..].join(&b';');
                Ok(OperatingSystemCommand::SystemNotification(
                    String::from_utf8(body)?,
                ))
            }
            SetCurrentWorkingDirectory => single_string!(CurrentWorkingDirectory),
            ITermProprietary => {
                self::ITermProprietary::parse(osc).map(OperatingSystemCommand::ITermProprietary)
            }
            RxvtProprietary => {
                let mut vec = vec![];
                for slice in osc.iter().skip(1) {
                    vec.push(String::from_utf8_lossy(slice).to_string());
                }
                Ok(OperatingSystemCommand::RxvtExtension(vec))
            }
            FinalTermSemanticPrompt => self::FinalTermSemanticPrompt::parse(osc)
                .map(OperatingSystemCommand::FinalTermSemanticPrompt),
            ProgramStatus => {
                self::ProgramStatus::parse(osc).map(OperatingSystemCommand::ProgramStatus)
            }
            ProgramResume => {
                self::ProgramResume::parse(osc).map(OperatingSystemCommand::ProgramResume)
            }
            ChangeColorNumber => Self::parse_change_color_number(osc),
            ResetColors => Self::parse_reset_colors(osc),

            ResetSpecialColor
            | ResetTextForegroundColor
            | ResetTextBackgroundColor
            | ResetTextCursorColor
            | ResetMouseForegroundColor
            | ResetMouseBackgroundColor
            | ResetTektronixForegroundColor
            | ResetTektronixBackgroundColor
            | ResetHighlightColor
            | ResetTektronixCursorColor
            | ResetHighlightForegroundColor => Self::parse_reset_dynamic_color_number(
                p1str.parse::<u8>().unwrap().saturating_sub(100),
            ),

            SetTextForegroundColor
            | SetTextBackgroundColor
            | SetTextCursorColor
            | SetMouseForegroundColor
            | SetMouseBackgroundColor
            | SetTektronixForegroundColor
            | SetTektronixBackgroundColor
            | SetHighlightBackgroundColor
            | SetTektronixCursorColor
            | SetHighlightForegroundColor => {
                Self::parse_change_dynamic_color_number(p1str.parse::<u8>().unwrap(), osc)
            }

            osc_code => bail!("{:?} not impl", osc_code),
        }
    }
}

macro_rules! osc_entries {
($(
    $( #[doc=$doc:expr] )*
    $label:ident = $value:expr
),* $(,)?) => {

#[derive(Debug, Clone, PartialEq, Eq, FromPrimitive, Hash, Copy)]
pub enum OperatingSystemCommandCode {
    $(
        $( #[doc=$doc] )*
        $label,
    )*
}

impl OscMap {
#[cfg(feature = "std")]
    fn new() -> Self {
        let mut code_to_variant = HashMap::new();
        let mut variant_to_code = HashMap::new();

        use OperatingSystemCommandCode::*;

        $(
            code_to_variant.insert($value, $label);
            variant_to_code.insert($label, $value);
        )*

        Self {
            code_to_variant,
            variant_to_code,
        }
    }

#[cfg(not(feature = "std"))]
    fn linear_search_code(code: &str) -> Option<OperatingSystemCommandCode> {
        use OperatingSystemCommandCode::*;
        match code {
        $(
            $value => Some($label),
        )*
            _ => None,
        }
    }

#[cfg(not(feature = "std"))]
    fn linear_search_variant(v: &OperatingSystemCommandCode) -> &'static str {
        use OperatingSystemCommandCode::*;
        match *v {
        $(
            $label => $value,
        )*
        }
    }

}
    };
}

osc_entries!(
    SetIconNameAndWindowTitle = "0",
    SetIconName = "1",
    SetWindowTitle = "2",
    SetXWindowProperty = "3",
    ChangeColorNumber = "4",
    ChangeSpecialColorNumber = "5",
    /// iTerm2
    ChangeTitleTabColor = "6",
    SetCurrentWorkingDirectory = "7",
    /// See https://gist.github.com/egmontkob/eb114294efbcd5adb1944c9f3cb5feda
    SetHyperlink = "8",
    /// iTerm2
    SystemNotification = "9",
    SetTextForegroundColor = "10",
    SetTextBackgroundColor = "11",
    SetTextCursorColor = "12",
    SetMouseForegroundColor = "13",
    SetMouseBackgroundColor = "14",
    SetTektronixForegroundColor = "15",
    SetTektronixBackgroundColor = "16",
    SetHighlightBackgroundColor = "17",
    SetTektronixCursorColor = "18",
    SetHighlightForegroundColor = "19",
    SetLogFileName = "46",
    SetFont = "50",
    EmacsShell = "51",
    ManipulateSelectionData = "52",
    ResetColors = "104",
    ResetSpecialColor = "105",
    ResetTextForegroundColor = "110",
    ResetTextBackgroundColor = "111",
    ResetTextCursorColor = "112",
    ResetMouseForegroundColor = "113",
    ResetMouseBackgroundColor = "114",
    ResetTektronixForegroundColor = "115",
    ResetTektronixBackgroundColor = "116",
    ResetHighlightColor = "117",
    ResetTektronixCursorColor = "118",
    ResetHighlightForegroundColor = "119",
    RxvtProprietary = "777",
    FinalTermSemanticPrompt = "133",
    ITermProprietary = "1337",
    /// See https://gist.github.com/mitchellh/7acae3abd8355c1c00287d67e96c913a
    ProgramStatus = "7501",
    /// See https://www.superlogical.com/rex/docs/build/program-resume/
    ProgramResume = "7577",
    /// Here the "Sun" suffix comes from the table in
    /// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Miscellaneous>
    /// that lays out various window related escape sequences.
    SetWindowTitleSun = "l",
    SetIconNameSun = "L",
);

struct OscMap {
    #[cfg(feature = "std")]
    code_to_variant: HashMap<&'static str, OperatingSystemCommandCode>,
    #[cfg(feature = "std")]
    variant_to_code: HashMap<OperatingSystemCommandCode, &'static str>,
}

#[cfg(feature = "std")]
static OSC_MAP: LazyLock<OscMap> = LazyLock::new(OscMap::new);

#[cfg(feature = "std")]
impl OperatingSystemCommandCode {
    fn from_code(code: &str) -> Option<Self> {
        OSC_MAP.code_to_variant.get(code).copied()
    }

    fn as_code(self) -> &'static str {
        OSC_MAP.variant_to_code.get(&self).unwrap()
    }
}

#[cfg(not(feature = "std"))]
impl OperatingSystemCommandCode {
    fn from_code(code: &str) -> Option<Self> {
        OscMap::linear_search_code(code)
    }

    fn as_code(self) -> &'static str {
        OscMap::linear_search_variant(&self)
    }
}

impl Display for OperatingSystemCommand {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        write!(f, "\x1b]")?;

        macro_rules! single_string {
            ($variant:ident, $s:expr) => {{
                let code = OperatingSystemCommandCode::$variant.as_code();
                match OperatingSystemCommandCode::$variant {
                    OperatingSystemCommandCode::SetWindowTitleSun
                    | OperatingSystemCommandCode::SetIconNameSun => {
                        // For the legacy sun terminals, the `l` and `L` OSCs are
                        // not separated by `;`.
                        write!(f, "{}{}", code, $s)?;
                    }
                    _ => {
                        // In the common case, the OSC is numeric and is separated
                        // from the rest of the string
                        write!(f, "{};{}", code, $s)?;
                    }
                }
            }};
        }

        use self::OperatingSystemCommand::*;
        match self {
            SetIconNameAndWindowTitle(title) => single_string!(SetIconNameAndWindowTitle, title),
            SetWindowTitle(title) => single_string!(SetWindowTitle, title),
            SetWindowTitleSun(title) => single_string!(SetWindowTitleSun, title),
            SetIconName(title) => single_string!(SetIconName, title),
            SetIconNameSun(title) => single_string!(SetIconNameSun, title),
            SetHyperlink(Some(link)) => link.fmt(f)?,
            SetHyperlink(None) => write!(f, "8;;")?,
            RxvtExtension(params) => write!(f, "777;{}", params.join(";"))?,
            Unspecified(v) => {
                for (idx, item) in v.iter().enumerate() {
                    if idx > 0 {
                        write!(f, ";")?;
                    }
                    f.write_str(&String::from_utf8_lossy(item))?;
                }
            }
            ClearSelection(s) => write!(f, "52;{}", s)?,
            QuerySelection(s) => write!(f, "52;{};?", s)?,
            SetSelection(s, val) => write!(f, "52;{};{}", s, base64_encode(val))?,
            SystemNotification(s) => write!(f, "9;{}", s)?,
            ITermProprietary(i) => i.fmt(f)?,
            FinalTermSemanticPrompt(i) => i.fmt(f)?,
            ResetColors(colors) => {
                write!(f, "104")?;
                for c in colors {
                    write!(f, ";{}", c)?;
                }
            }
            ChangeColorNumber(specs) => {
                write!(f, "4;")?;
                for pair in specs {
                    write!(f, "{};{}", pair.palette_index, pair.color)?
                }
            }
            ChangeDynamicColors(first_color, colors) => {
                write!(f, "{}", *first_color as u8)?;
                for color in colors {
                    write!(f, ";{}", color)?
                }
            }
            ResetDynamicColor(color) => {
                write!(f, "{}", 100 + *color as u8)?;
            }
            CurrentWorkingDirectory(s) => write!(f, "7;{}", s)?,
            ConEmuProgress(Progress::None) => write!(f, "9;4;0")?,
            ConEmuProgress(Progress::SetPercentage(pct)) => write!(f, "9;4;1;{pct}")?,
            ConEmuProgress(Progress::SetError(pct)) => write!(f, "9;4;2;{pct}")?,
            ConEmuProgress(Progress::SetIndeterminate) => write!(f, "9;4;3")?,
            ConEmuProgress(Progress::Paused) => write!(f, "9;4;4")?,
            ProgramStatus(status) => status.fmt(f)?,
            ProgramResume(resume) => resume.fmt(f)?,
        };
        // Use the longer form ST as neovim doesn't like the BEL version
        write!(f, "\x1b\\")?;
        Ok(())
    }
}

/// https://gitlab.freedesktop.org/Per_Bothner/specifications/blob/master/proposals/semantic-prompts.md
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalTermClick {
    /// Allow motion only within the single input line using left/right arrow keys
    Line,
    /// Allow moving between multiple lines of input using left/right arrow keys
    MultipleLine,
    /// Allow left/right and conservative up/down arrow motion
    ConservativeVertical,
    /// Allow left/right and up/down motion, and the line editor ensures that
    /// there are no spurious trailing spaces at ends of lines and that vertical
    /// motion across shorter lines causes some horizontal cursor motion.
    SmartVertical,
}

impl core::convert::TryFrom<&str> for FinalTermClick {
    type Error = crate::Error;
    fn try_from(s: &str) -> Result<Self> {
        match s {
            "line" => Ok(Self::Line),
            "m" => Ok(Self::MultipleLine),
            "v" => Ok(Self::ConservativeVertical),
            "w" => Ok(Self::SmartVertical),
            _ => bail!("invalid FinalTermClick {}", s),
        }
    }
}

impl Display for FinalTermClick {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        match self {
            Self::Line => write!(f, "line"),
            Self::MultipleLine => write!(f, "m"),
            Self::ConservativeVertical => write!(f, "v"),
            Self::SmartVertical => write!(f, "w"),
        }
    }
}

/// https://gitlab.freedesktop.org/Per_Bothner/specifications/blob/master/proposals/semantic-prompts.md
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalTermPromptKind {
    /// A normal left side primary prompt
    Initial,
    /// A right-aligned prompt
    RightSide,
    /// A continuation prompt for an input that can be edited
    Continuation,
    /// A continuation prompt where the input cannot be edited
    Secondary,
}

impl Default for FinalTermPromptKind {
    fn default() -> Self {
        Self::Initial
    }
}

impl core::convert::TryFrom<&str> for FinalTermPromptKind {
    type Error = crate::Error;
    fn try_from(s: &str) -> Result<Self> {
        match s {
            "i" => Ok(Self::Initial),
            "r" => Ok(Self::RightSide),
            "c" => Ok(Self::Continuation),
            "s" => Ok(Self::Secondary),
            _ => bail!("invalid FinalTermPromptKind {}", s),
        }
    }
}

impl Display for FinalTermPromptKind {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        match self {
            Self::Initial => write!(f, "i"),
            Self::RightSide => write!(f, "r"),
            Self::Continuation => write!(f, "c"),
            Self::Secondary => write!(f, "s"),
        }
    }
}

/// https://gitlab.freedesktop.org/Per_Bothner/specifications/blob/master/proposals/semantic-prompts.md
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalTermSemanticPrompt {
    /// Do a "fresh line"; if the cursor is at the left margin then
    /// do nothing, otherwise perform the equivalent of "\r\n"
    FreshLine,

    /// Do a "fresh line" as above and then place the terminal into
    /// prompt mode; the output between now and the next marker is
    /// considered part of the prompt.
    FreshLineAndStartPrompt {
        aid: Option<String>,
        cl: Option<FinalTermClick>,
        /// Whether the shell redraws the whole prompt when the window is
        /// resized. `redraw=0` (kitty) and `redraw=last` (Ghostty, for
        /// bash) say it does not.
        redraw: bool,
    },

    /// Denote the end of a command output and then perform FreshLine
    MarkEndOfCommandWithFreshLine {
        aid: Option<String>,
        cl: Option<FinalTermClick>,
    },

    /// Start a prompt. The second field is the shell's `redraw` claim
    /// when it states one, as on OSC 133;A.
    StartPrompt(FinalTermPromptKind, Option<bool>),

    /// Mark the end of a prompt and the start of the user input.
    /// The terminal considers all subsequent output to be "user input"
    /// until the next semantic marker.
    MarkEndOfPromptAndStartOfInputUntilNextMarker,

    /// Mark the end of a prompt and the start of the user input.
    /// The terminal considers all subsequent output to be "user input"
    /// until the end of the line.
    MarkEndOfPromptAndStartOfInputUntilEndOfLine,

    MarkEndOfInputAndStartOfOutput {
        aid: Option<String>,
    },

    /// Indicates the result of the command
    CommandStatus {
        status: i32,
        aid: Option<String>,
    },
}

impl FinalTermSemanticPrompt {
    fn parse(osc: &[&[u8]]) -> Result<Self> {
        ensure!(osc.len() > 1, "not enough args");
        let param = String::from_utf8_lossy(osc[1]);

        macro_rules! single {
            ($variant:ident, $text:expr) => {
                if osc.len() == 2 && param == $text {
                    return Ok(FinalTermSemanticPrompt::$variant);
                }
            };
        }

        single!(FreshLine, "L");
        single!(MarkEndOfPromptAndStartOfInputUntilNextMarker, "B");
        single!(MarkEndOfPromptAndStartOfInputUntilEndOfLine, "I");

        let mut params = HashMap::new();
        use core::convert::TryInto;

        for s in osc.iter().skip(if param == "D" { 3 } else { 2 }) {
            if let Some(equal) = s.iter().position(|c| *c == b'=') {
                let key = &s[..equal];
                let value = &s[equal + 1..];
                params.insert(str::from_utf8(key)?, str::from_utf8(value)?);
            } else if !s.is_empty() {
                bail!("malformed FinalTermSemanticPrompt");
            }
        }

        if param == "A" {
            return Ok(Self::FreshLineAndStartPrompt {
                aid: params.get("aid").map(|&s| s.to_owned()),
                cl: match params.get("cl") {
                    Some(&cl) => Some(cl.try_into()?),
                    None => None,
                },
                redraw: matches!(params.get("redraw"), None | Some(&"1")),
            });
        }

        if param == "C" {
            return Ok(Self::MarkEndOfInputAndStartOfOutput {
                aid: params.get("aid").map(|&s| s.to_owned()),
            });
        }

        if param == "D" {
            let status = match osc.get(2).map(|&p| p) {
                Some(s) => match str::from_utf8(s) {
                    Ok(s) => s.parse().unwrap_or(0),
                    _ => 0,
                },
                _ => 0,
            };

            return Ok(Self::CommandStatus {
                status,
                aid: params.get("aid").map(|&s| s.to_owned()),
            });
        }

        if param == "N" {
            return Ok(Self::MarkEndOfCommandWithFreshLine {
                aid: params.get("aid").map(|&s| s.to_owned()),
                cl: match params.get("cl") {
                    Some(&cl) => Some(cl.try_into()?),
                    None => None,
                },
            });
        }

        if param == "P" {
            return Ok(Self::StartPrompt(
                match params.get("k") {
                    Some(&cl) => cl.try_into()?,
                    None => FinalTermPromptKind::default(),
                },
                params.get("redraw").map(|&redraw| redraw == "1"),
            ));
        }

        bail!(
            "invalid FinalTermSemanticPrompt p1:{:?}, params:{:?}",
            param,
            params
        );
    }
}

impl Display for FinalTermSemanticPrompt {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        write!(f, "133;")?;
        match self {
            Self::FreshLine => write!(f, "L")?,
            Self::FreshLineAndStartPrompt { aid, cl, redraw } => {
                write!(f, "A")?;
                if let Some(aid) = aid {
                    write!(f, ";aid={}", aid)?;
                }
                if let Some(cl) = cl {
                    write!(f, ";cl={}", cl)?;
                }
                if !redraw {
                    write!(f, ";redraw=0")?;
                }
            }
            Self::MarkEndOfCommandWithFreshLine { aid, cl } => {
                write!(f, "N")?;
                if let Some(aid) = aid {
                    write!(f, ";aid={}", aid)?;
                }
                if let Some(cl) = cl {
                    write!(f, ";cl={}", cl)?;
                }
            }
            Self::StartPrompt(kind, redraw) => {
                write!(f, "P;k={}", kind)?;
                if let Some(redraw) = redraw {
                    write!(f, ";redraw={}", if *redraw { 1 } else { 0 })?;
                }
            }
            Self::MarkEndOfPromptAndStartOfInputUntilNextMarker => write!(f, "B")?,
            Self::MarkEndOfPromptAndStartOfInputUntilEndOfLine => write!(f, "I")?,
            Self::MarkEndOfInputAndStartOfOutput { aid } => {
                write!(f, "C")?;
                if let Some(aid) = aid {
                    write!(f, ";aid={}", aid)?;
                }
            }
            Self::CommandStatus {
                status,
                aid: Some(aid),
            } => {
                write!(f, "D;{};err={};aid={}", status, status, aid)?;
            }
            Self::CommandStatus { status, aid: None } => {
                write!(f, "D;{}", status)?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    None,
    SetPercentage(u8),
    SetError(u8),
    SetIndeterminate,
    Paused,
}

/// OSC 7501, the program status protocol: a program tells the terminal
/// whether it is working, waiting on the user, done or failed.
/// <https://gist.github.com/mitchellh/7acae3abd8355c1c00287d67e96c913a>
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgramStatus {
    /// `7501;?` asks whether the terminal reads reports; a terminal that
    /// does answers with the same body.
    Query,
    Report(ProgramStatusReport),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    Clear,
}

impl ProgramState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Error => "error",
            Self::Clear => "clear",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramBlockedKind {
    Permission,
    Question,
    Auth,
}

impl ProgramBlockedKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramStatusReport {
    pub state: ProgramState,
    /// Slash separated record path; `None` is the root record.
    pub id: Option<String>,
    pub app: Option<String>,
    pub kind: Option<ProgramBlockedKind>,
    pub progress: Option<u8>,
    /// Decoded from base64, free of control characters.
    pub title: Option<String>,
    /// Decoded from base64, free of control characters.
    pub msg: Option<String>,
}

// Limits from the spec; a report that breaks one is discarded whole.
const PROGRAM_STATUS_MAX_SEQUENCE: usize = 4096;
const PROGRAM_STATUS_MAX_KEY: usize = 16;
const PROGRAM_STATUS_MAX_APP: usize = 32;
const PROGRAM_STATUS_MAX_ID: usize = 128;
const PROGRAM_STATUS_MAX_ID_SEGMENT: usize = 32;
const PROGRAM_STATUS_MAX_ID_DEPTH: usize = 8;
const PROGRAM_STATUS_MAX_TITLE: (usize, usize) = (256, 192);
const PROGRAM_STATUS_MAX_MSG: (usize, usize) = (2732, 2048);

impl ProgramStatus {
    fn parse(osc: &[&[u8]]) -> Result<Self> {
        // Values never contain `;` (base64 has none), so a well formed
        // sequence has exactly one parameter after the code.
        ensure!(osc.len() == 2, "wrong param count");
        let body = osc[1];
        if body == b"?" {
            return Ok(Self::Query);
        }
        // `ESC ] 7501 ;` plus a two byte ST frame the body.
        ensure!(
            body.len() + 9 <= PROGRAM_STATUS_MAX_SEQUENCE,
            "program status too long"
        );
        let body = String::from_utf8(body.to_vec())?;

        let mut state = None;
        let mut id = None;
        let mut app = None;
        let mut kind = None;
        let mut progress = None;
        let mut title = None;
        let mut msg = None;
        for pair in body.split(':') {
            // Malformed pairs and unknown keys are skipped; a repeated key
            // keeps its last value.
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            if key.is_empty()
                || key.len() > PROGRAM_STATUS_MAX_KEY
                || !key.bytes().all(|b| b.is_ascii_lowercase())
                || !value.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
                })
            {
                continue;
            }
            match key {
                "state" => state = Some(value),
                "id" => id = Some(value),
                "app" => app = Some(value),
                "kind" => kind = Some(value),
                "progress" => progress = Some(value),
                "title" => title = Some(value),
                "msg" => msg = Some(value),
                _ => {}
            }
        }

        let state = match state {
            Some("idle") => ProgramState::Idle,
            Some("working") => ProgramState::Working,
            Some("done") => ProgramState::Done,
            Some("blocked") => ProgramState::Blocked,
            Some("error") => ProgramState::Error,
            Some("clear") => ProgramState::Clear,
            other => bail!("program status state {:?}", other),
        };
        let id = match id.filter(|id| !id.is_empty()) {
            Some(id) => {
                ensure!(
                    id.len() <= PROGRAM_STATUS_MAX_ID,
                    "program status id too long"
                );
                let mut depth = 0;
                for segment in id.split('/') {
                    depth += 1;
                    ensure!(
                        depth <= PROGRAM_STATUS_MAX_ID_DEPTH
                            && is_program_status_name(segment, PROGRAM_STATUS_MAX_ID_SEGMENT),
                        "program status id {:?}",
                        id
                    );
                }
                Some(id.to_string())
            }
            None => None,
        };
        let app = match app.filter(|app| !app.is_empty()) {
            Some(app) => {
                ensure!(
                    is_program_status_name(app, PROGRAM_STATUS_MAX_APP),
                    "program status app {:?}",
                    app
                );
                Some(app.to_string())
            }
            None => None,
        };
        let kind = match (state, kind) {
            (ProgramState::Blocked, Some("permission")) => Some(ProgramBlockedKind::Permission),
            (ProgramState::Blocked, Some("question")) => Some(ProgramBlockedKind::Question),
            (ProgramState::Blocked, Some("auth")) => Some(ProgramBlockedKind::Auth),
            _ => None,
        };
        let progress = match state {
            ProgramState::Working | ProgramState::Blocked => progress
                .and_then(|p| p.parse::<u8>().ok())
                .filter(|p| *p <= 100),
            _ => None,
        };
        let title = decode_program_status_text(title, PROGRAM_STATUS_MAX_TITLE)?;
        let msg = decode_program_status_text(msg, PROGRAM_STATUS_MAX_MSG)?;

        Ok(Self::Report(ProgramStatusReport {
            state,
            id,
            app,
            kind,
            progress,
            title,
            msg,
        }))
    }
}

fn is_program_status_name(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'))
}

fn decode_program_status_text(
    value: Option<&str>,
    (max_encoded, max_decoded): (usize, usize),
) -> Result<Option<String>> {
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    ensure!(value.len() <= max_encoded, "program status text too long");
    // Padding is optional in this protocol.
    let bytes = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    )
    .decode(value)
    .map_err(|err| format_err!("program status base64: {:#}", err))?;
    ensure!(bytes.len() <= max_decoded, "program status text too long");
    let text = String::from_utf8(bytes)?;
    ensure!(
        !text.chars().any(char::is_control),
        "program status text has a control character"
    );
    // Bidi overrides and invisible characters could make the text read as
    // something else once it is shown, so drop them.
    let text: String = text
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{061c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{2069}'
                    | '\u{feff}'
            )
        })
        .collect();
    Ok((!text.is_empty()).then_some(text))
}

impl Display for ProgramStatus {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        write!(f, "7501;")?;
        let report = match self {
            Self::Query => return write!(f, "?"),
            Self::Report(report) => report,
        };
        write!(f, "state={}", report.state.as_str())?;
        if let Some(id) = &report.id {
            write!(f, ":id={}", id)?;
        }
        if let Some(app) = &report.app {
            write!(f, ":app={}", app)?;
        }
        if let Some(kind) = report.kind {
            write!(f, ":kind={}", kind.as_str())?;
        }
        if let Some(progress) = report.progress {
            write!(f, ":progress={}", progress)?;
        }
        if let Some(title) = &report.title {
            write!(f, ":title={}", base64_encode(title))?;
        }
        if let Some(msg) = &report.msg {
            write!(f, ":msg={}", base64_encode(msg))?;
        }
        Ok(())
    }
}

/// OSC 7577, the Program Resume Protocol: a program tells the terminal how
/// to resume it after a restart, authenticated with a per-PTY token.
/// <https://www.superlogical.com/rex/docs/build/program-resume/>
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgramResume {
    /// `7577;?` is reserved for future use; terminals MUST ignore it without
    /// sending any reply.
    Query,
    /// A framed report ending with `:mac=<64 lowercase hex>`. Terminals MUST
    /// verify `mac` (over `signed_body`) and `time` before looking at
    /// `report`: MAC or time failures are ignored completely, while semantic
    /// errors in `report` reject the report and clear records owned by
    /// `owner_pid`.
    Packet(ProgramResumePacket),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramResumePacket {
    /// Exact raw body bytes before the final `:mac=`, used to verify
    /// `SHA-256(signed_body + ":" + OSC7577_TOKEN) == mac`.
    pub signed_body: String,
    /// 32-byte SHA-256 MAC decoded from the trailing `mac=<64 lowercase hex>`.
    pub mac: [u8; 32],
    /// Positive Unix timestamp in seconds if a valid `time=` key was present
    /// (and no `time=` key was malformed or conflicting). `None` means the
    /// report MUST be ignored.
    pub time: Option<u64>,
    /// Owning process ID if a single valid positive `pid=` key fitting in a
    /// POSIX `pid_t` (`1..=i32::MAX`) was present.
    pub owner_pid: Option<u32>,
    /// Strict semantic parse result of `signed_body`.
    pub report: core::result::Result<ProgramResumeReport, ProgramResumeRejectReason>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgramResumeAction {
    /// Resume command (`argv[0]` is a bare command name or absolute path) and
    /// optional absolute working directory (`cwd`).
    Resume {
        argv: Vec<String>,
        cwd: Option<String>,
    },
    /// `clear=1`: remove the matching record for `pid`.
    Clear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramResumeReport {
    pub pid: u32,
    pub time: u64,
    pub action: ProgramResumeAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramResumeRejectReason {
    MalformedPair,
    DuplicateKey,
    MissingPid,
    InvalidPid,
    MissingTime,
    InvalidTime,
    MissingAction,
    ConflictingAction,
    InvalidClear,
    InvalidArgv,
    TooManyArgs,
    InvalidCwd,
    InvalidNeed,
    UnsupportedNeed,
    InvalidBase64,
    InvalidUtf8,
    ControlCharacter,
}

/// Maximum full OSC 7577 sequence length accepted by the parser (well above
/// the spec minimum of 2048 bytes). Sequences longer than this cannot be
/// verified and are ignored.
pub const PROGRAM_RESUME_MAX_SEQUENCE: usize = 16384;

/// Maximum number of elements in `argv` (well above the spec minimum of 64).
pub const PROGRAM_RESUME_MAX_ARGV: usize = 256;

const PROGRAM_RESUME_SUPPORTED_KEYS: &[&str] =
    &["pid", "time", "mac", "argv", "cwd", "clear", "need"];

/// Check whether a decoded string is free of OSC 7577 disallowed control
/// characters (`U+0000..=U+001F`, `U+007F`, `U+0080..=U+009F`).
pub fn is_valid_program_resume_text(s: &str) -> bool {
    !s.chars()
        .any(|c| matches!(c as u32, 0x00..=0x1F | 0x7F..=0x9F))
}

/// Check whether `arg0` is a valid OSC 7577 executable name: either a bare
/// command name (not empty, not `.` or `..`, not starting with `-`, no `/`)
/// or an absolute POSIX path (starts with `/`, not `/` or ending with `/`).
pub fn is_valid_program_resume_argv0(arg0: &str) -> bool {
    if arg0.is_empty() || !is_valid_program_resume_text(arg0) {
        return false;
    }
    if arg0.contains('/') {
        arg0.starts_with('/') && arg0.len() > 1 && !arg0.ends_with('/')
    } else {
        !arg0.starts_with('-') && arg0 != "." && arg0 != ".."
    }
}

/// Check whether `cwd` is a valid OSC 7577 absolute working directory.
pub fn is_valid_program_resume_cwd(cwd: &str) -> bool {
    !cwd.is_empty() && cwd.starts_with('/') && is_valid_program_resume_text(cwd)
}

fn parse_program_resume_positive_u64(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !matches!(bytes[0], b'1'..=b'9') {
        return None;
    }
    if !bytes[1..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let val = s.parse::<u64>().ok()?;
    if val > i64::MAX as u64 {
        return None;
    }
    Some(val)
}

fn parse_program_resume_pid(s: &str) -> Option<u32> {
    let val = parse_program_resume_positive_u64(s)?;
    if val == 0 || val > i32::MAX as u64 {
        return None;
    }
    Some(val as u32)
}

fn is_program_resume_key(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase())
}

fn is_program_resume_value(s: &str) -> bool {
    s.bytes().all(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
    })
}

fn decode_program_resume_b64(
    encoded: &str,
) -> core::result::Result<String, ProgramResumeRejectReason> {
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

    // Spec: "Padding is optional. An element that has padding MUST have the
    // correct amount." `Indifferent` accepts partial padding like `YQ=`, so
    // pick strict canonical padding whenever `=` appears and no padding
    // otherwise.
    let padding_mode = if encoded.contains('=') {
        DecodePaddingMode::RequireCanonical
    } else {
        DecodePaddingMode::RequireNone
    };
    let bytes = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(padding_mode),
    )
    .decode(encoded)
    .map_err(|_| ProgramResumeRejectReason::InvalidBase64)?;
    let text = String::from_utf8(bytes).map_err(|_| ProgramResumeRejectReason::InvalidUtf8)?;
    if !is_valid_program_resume_text(&text) {
        return Err(ProgramResumeRejectReason::ControlCharacter);
    }
    Ok(text)
}

fn parse_program_resume_mac(mac_hex: &str) -> Option<[u8; 32]> {
    if mac_hex.len() != 64
        || !mac_hex
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let mut out = [0u8; 32];
    hex::decode_to_slice(mac_hex, &mut out).ok()?;
    Some(out)
}

fn extract_program_resume_envelope_fields(signed_body: &str) -> (Option<u64>, Option<u32>) {
    let mut time_val: Option<u64> = None;
    let mut time_invalid = false;
    let mut pid_val: Option<u32> = None;
    let mut pid_count = 0usize;
    let mut pid_invalid = false;

    for pair in signed_body.split(':') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        match key {
            "time" => match parse_program_resume_positive_u64(value) {
                Some(t) => {
                    if let Some(prev) = time_val {
                        if prev != t {
                            time_invalid = true;
                        }
                    } else {
                        time_val = Some(t);
                    }
                }
                None => time_invalid = true,
            },
            "pid" => {
                pid_count += 1;
                match parse_program_resume_pid(value) {
                    Some(p) => pid_val = Some(p),
                    None => pid_invalid = true,
                }
            }
            _ => {}
        }
    }

    let time = if time_invalid { None } else { time_val };
    let owner_pid = if pid_count == 1 && !pid_invalid {
        pid_val
    } else {
        None
    };
    (time, owner_pid)
}

fn parse_program_resume_report(
    signed_body: &str,
) -> core::result::Result<ProgramResumeReport, ProgramResumeRejectReason> {
    use alloc::collections::BTreeSet;

    let mut seen_keys: BTreeSet<&str> = BTreeSet::new();
    let mut pid: Option<&str> = None;
    let mut time: Option<&str> = None;
    let mut argv: Option<&str> = None;
    let mut cwd: Option<&str> = None;
    let mut clear: Option<&str> = None;
    let mut need: Option<&str> = None;

    for pair in signed_body.split(':') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(ProgramResumeRejectReason::MalformedPair);
        };
        if !is_program_resume_key(key) || !is_program_resume_value(value) {
            return Err(ProgramResumeRejectReason::MalformedPair);
        }
        if key == "mac" || !seen_keys.insert(key) {
            return Err(ProgramResumeRejectReason::DuplicateKey);
        }
        match key {
            "pid" => pid = Some(value),
            "time" => time = Some(value),
            "argv" => argv = Some(value),
            "cwd" => cwd = Some(value),
            "clear" => clear = Some(value),
            "need" => need = Some(value),
            _ => {}
        }
    }

    let pid = match pid {
        Some(raw) => parse_program_resume_pid(raw).ok_or(ProgramResumeRejectReason::InvalidPid)?,
        None => return Err(ProgramResumeRejectReason::MissingPid),
    };
    let time = match time {
        Some(raw) => {
            parse_program_resume_positive_u64(raw).ok_or(ProgramResumeRejectReason::InvalidTime)?
        }
        None => return Err(ProgramResumeRejectReason::MissingTime),
    };

    if let Some(need_raw) = need {
        if need_raw.is_empty() {
            return Err(ProgramResumeRejectReason::InvalidNeed);
        }
        for req_key in need_raw.split(',') {
            if !is_program_resume_key(req_key) {
                return Err(ProgramResumeRejectReason::InvalidNeed);
            }
            if !PROGRAM_RESUME_SUPPORTED_KEYS.contains(&req_key) {
                return Err(ProgramResumeRejectReason::UnsupportedNeed);
            }
        }
    }

    let decoded_cwd = match cwd {
        Some(raw) => {
            if raw.is_empty() {
                return Err(ProgramResumeRejectReason::InvalidCwd);
            }
            let dir = decode_program_resume_b64(raw)?;
            if !is_valid_program_resume_cwd(&dir) {
                return Err(ProgramResumeRejectReason::InvalidCwd);
            }
            Some(dir)
        }
        None => None,
    };

    let action = match (argv, clear) {
        (Some(_), Some(_)) => return Err(ProgramResumeRejectReason::ConflictingAction),
        (None, None) => return Err(ProgramResumeRejectReason::MissingAction),
        (None, Some(raw)) => {
            if raw != "1" {
                return Err(ProgramResumeRejectReason::InvalidClear);
            }
            ProgramResumeAction::Clear
        }
        (Some(raw), None) => {
            if raw.is_empty() {
                return Err(ProgramResumeRejectReason::InvalidArgv);
            }
            let mut decoded_argv = Vec::new();
            for (idx, elem) in raw.split(',').enumerate() {
                if decoded_argv.len() >= PROGRAM_RESUME_MAX_ARGV {
                    return Err(ProgramResumeRejectReason::TooManyArgs);
                }
                if elem.is_empty() {
                    if idx == 0 {
                        return Err(ProgramResumeRejectReason::InvalidArgv);
                    }
                    decoded_argv.push(String::new());
                    continue;
                }
                let arg = decode_program_resume_b64(elem)?;
                if idx == 0 && !is_valid_program_resume_argv0(&arg) {
                    return Err(ProgramResumeRejectReason::InvalidArgv);
                }
                decoded_argv.push(arg);
            }
            if decoded_argv.is_empty() {
                return Err(ProgramResumeRejectReason::InvalidArgv);
            }
            ProgramResumeAction::Resume {
                argv: decoded_argv,
                cwd: decoded_cwd,
            }
        }
    };

    Ok(ProgramResumeReport { pid, time, action })
}

// Kaku only reads reports; the encoder exists for the round-trip tests.
#[cfg(test)]
impl ProgramResumeReport {
    /// Encode this report's canonical body prior to `:mac=<hex>`.
    pub fn encode_signed_body(&self) -> String {
        let mut out = format!("pid={}:time={}", self.pid, self.time);
        match &self.action {
            ProgramResumeAction::Clear => {
                out.push_str(":clear=1");
            }
            ProgramResumeAction::Resume { argv, cwd } => {
                out.push_str(":argv=");
                for (idx, arg) in argv.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    if !arg.is_empty() {
                        out.push_str(&base64_encode(arg));
                    }
                }
                if let Some(dir) = cwd {
                    out.push_str(":cwd=");
                    out.push_str(&base64_encode(dir));
                }
            }
        }
        out
    }
}

impl ProgramResume {
    fn parse(osc: &[&[u8]]) -> Result<Self> {
        ensure!(osc.len() == 2, "wrong param count");
        let body = osc[1];
        if body == b"?" {
            return Ok(Self::Query);
        }
        // `ESC ] 7577 ;` (7 bytes) plus a 2-byte ST (`ESC \`) frame the body.
        ensure!(
            body.len() + 9 <= PROGRAM_RESUME_MAX_SEQUENCE,
            "program resume too long"
        );
        ensure!(body.is_ascii(), "program resume non-ascii");
        let body_str = str::from_utf8(body)?;
        let Some((signed_body, mac_hex)) = body_str.rsplit_once(":mac=") else {
            bail!("program resume missing trailing mac");
        };
        ensure!(!signed_body.is_empty(), "program resume empty body");
        let Some(mac) = parse_program_resume_mac(mac_hex) else {
            bail!("program resume invalid mac");
        };
        let (time, owner_pid) = extract_program_resume_envelope_fields(signed_body);
        let report = parse_program_resume_report(signed_body);
        Ok(Self::Packet(ProgramResumePacket {
            signed_body: signed_body.to_string(),
            mac,
            time,
            owner_pid,
            report,
        }))
    }
}

impl Display for ProgramResume {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        write!(f, "7577;")?;
        match self {
            Self::Query => write!(f, "?"),
            Self::Packet(packet) => {
                write!(f, "{}:mac={}", packet.signed_body, hex::encode(packet.mac))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ITermProprietary {
    /// The "Set Mark" command allows you to record a location and then jump back to it later
    SetMark,
    /// To bring iTerm2 to the foreground
    StealFocus,
    /// To erase the scrollback history
    ClearScrollback,
    /// To inform iTerm2 of the current directory to help semantic history
    CurrentDir(String),
    /// To change the session's profile on the fly
    SetProfile(String),
    /// Currently defined values for the string parameter are "rule", "find", "font"
    /// or an empty string.  iTerm2 will go into paste mode until EndCopy is received.
    CopyToClipboard(String),
    /// Ends CopyToClipboard mode in iTerm2.
    EndCopy,
    /// The boolean should be yes or no. This shows or hides the cursor guide
    HighlightCursorLine(bool),
    /// Request that the terminal send a ReportCellSize response
    RequestCellSize,
    /// The response to RequestCellSize.  The height and width are the dimensions
    /// of a cell measured in points according to the docs, but in practice, they
    /// are actually pixels.
    /// If scale is_some(), the width and height will be multiplied by scale to
    /// get the true device dimensions
    ReportCellSize {
        height_pixels: NotNan<f32>,
        width_pixels: NotNan<f32>,
        scale: Option<NotNan<f32>>,
    },
    /// Place a string in the systems pasteboard
    Copy(String),
    /// Each iTerm2 session has internal variables (as described in
    /// <https://www.iterm2.com/documentation-badges.html>). This escape sequence reports
    /// a variable's value.  The response is another ReportVariable.
    ReportVariable(String),
    /// User-defined variables may be set with the following escape sequence
    SetUserVar {
        name: String,
        value: String,
    },
    SetBadgeFormat(String),
    /// Download file data from the application.
    File(Box<ITermFileData>),

    /// Configure unicode version
    UnicodeVersion(ITermUnicodeVersionOp),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ITermUnicodeVersionOp {
    Set(u8),
    Push(Option<String>),
    Pop(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ITermFileData {
    /// file name
    pub name: Option<String>,
    /// size of the data in bytes; this is used by iterm to show progress
    /// while waiting for the rest of the payload
    pub size: Option<usize>,
    /// width to render
    pub width: ITermDimension,
    /// height to render
    pub height: ITermDimension,
    /// if true, preserve aspect ratio when fitting to width/height
    pub preserve_aspect_ratio: bool,
    /// if true, attempt to display in the terminal rather than downloading to
    /// the users download directory
    pub inline: bool,
    /// if true, do not move the cursor
    pub do_not_move_cursor: bool,
    /// The data to transfer
    pub data: Vec<u8>,
}

impl ITermFileData {
    fn parse(osc: &[&[u8]]) -> Result<Self> {
        let mut params = HashMap::new();

        // Unfortunately, the encoding for the file download data is
        // awkward to fit in the conventional OSC data that our parser
        // expects at a higher level.
        // We have a mix of '=', ';' and ':' separated keys and values,
        // and a number of them are optional.
        // ESC ] 1337 ; File = [optional arguments] : base-64 encoded file contents ^G

        let mut data = None;

        let last = osc.len() - 1;
        for (idx, s) in osc.iter().enumerate().skip(1) {
            let param = if idx == 1 {
                if s.len() >= 5 {
                    // skip over File=
                    &s[5..]
                } else {
                    bail!("failed to parse file data; File= not found");
                }
            } else {
                s
            };

            let param = if idx == last {
                // The final argument contains `:base64`, so look for that
                if let Some(colon) = param.iter().position(|c| *c == b':') {
                    data = Some(base64_decode(&param[colon + 1..])?);
                    &param[..colon]
                } else {
                    // If we don't find the colon in the last piece, we've
                    // got nothing useful
                    bail!("failed to parse file data; no colon found");
                }
            } else {
                param
            };

            // eg: `File=;size=1234` case. <https://github.com/wezterm/wezterm/issues/1291>
            if param.is_empty() {
                continue;
            }

            // look for k=v in param
            if let Some(equal) = param.iter().position(|c| *c == b'=') {
                let key = &param[..equal];
                let value = &param[equal + 1..];
                params.insert(str::from_utf8(key)?, str::from_utf8(value)?);
            } else if idx != last {
                bail!("failed to parse file data; no equals found");
            }
        }

        let name = params
            .get("name")
            .and_then(|s| base64_decode(s).ok())
            .and_then(|b| String::from_utf8(b).ok());
        let size = params.get("size").and_then(|s| s.parse().ok());
        let width = params
            .get("width")
            .and_then(|s| ITermDimension::parse(s).ok())
            .unwrap_or(ITermDimension::Automatic);
        let height = params
            .get("height")
            .and_then(|s| ITermDimension::parse(s).ok())
            .unwrap_or(ITermDimension::Automatic);
        let preserve_aspect_ratio = params
            .get("preserveAspectRatio")
            .map(|s| *s != "0")
            .unwrap_or(true);
        let inline = params.get("inline").map(|s| *s != "0").unwrap_or(false);
        let do_not_move_cursor = params
            .get("doNotMoveCursor")
            .map(|s| *s != "0")
            .unwrap_or(false);
        let data = data.ok_or_else(|| format!("didn't set data"))?;
        Ok(Self {
            name,
            size,
            width,
            height,
            preserve_aspect_ratio,
            inline,
            do_not_move_cursor,
            data,
        })
    }
}

impl Display for ITermFileData {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        write!(f, "File")?;
        let mut sep = "=";
        let emit_sep = |sep, f: &mut Formatter| -> core::result::Result<&str, FmtError> {
            write!(f, "{}", sep)?;
            Ok(";")
        };
        if let Some(size) = self.size {
            sep = emit_sep(sep, f)?;
            write!(f, "size={}", size)?;
        }
        if let Some(ref name) = self.name {
            sep = emit_sep(sep, f)?;
            write!(f, "name={}", base64_encode(name))?;
        }
        if self.width != ITermDimension::Automatic {
            sep = emit_sep(sep, f)?;
            write!(f, "width={}", self.width)?;
        }
        if self.height != ITermDimension::Automatic {
            sep = emit_sep(sep, f)?;
            write!(f, "height={}", self.height)?;
        }
        if !self.preserve_aspect_ratio {
            sep = emit_sep(sep, f)?;
            write!(f, "preserveAspectRatio=0")?;
        }
        if self.inline {
            sep = emit_sep(sep, f)?;
            write!(f, "inline=1")?;
        }
        if self.do_not_move_cursor {
            sep = emit_sep(sep, f)?;
            write!(f, "doNotMoveCursor=1")?;
        }
        // Ensure that we emit a sep if we didn't already.
        // It will still be set to '=' in that case.
        if sep == "=" {
            write!(f, "=")?;
        }
        write!(f, ":{}", base64_encode(&self.data))?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ITermDimension {
    Automatic,
    Cells(i64),
    Pixels(i64),
    Percent(i64),
}

impl Default for ITermDimension {
    fn default() -> Self {
        Self::Automatic
    }
}

impl Display for ITermDimension {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        use self::ITermDimension::*;
        match self {
            Automatic => write!(f, "auto"),
            Cells(n) => write!(f, "{}", n),
            Pixels(n) => write!(f, "{}px", n),
            Percent(n) => write!(f, "{}%", n),
        }
    }
}

impl core::str::FromStr for ITermDimension {
    type Err = crate::Error;
    fn from_str(s: &str) -> Result<Self> {
        ITermDimension::parse(s)
    }
}

impl ITermDimension {
    fn parse(s: &str) -> Result<Self> {
        if s == "auto" {
            Ok(ITermDimension::Automatic)
        } else if s.ends_with("px") {
            let s = &s[..s.len() - 2];
            let num = s.parse()?;
            Ok(ITermDimension::Pixels(num))
        } else if s.ends_with('%') {
            let s = &s[..s.len() - 1];
            let num = s.parse()?;
            Ok(ITermDimension::Percent(num))
        } else {
            let num = s.parse()?;
            Ok(ITermDimension::Cells(num))
        }
    }

    /// Convert the dimension into a number of pixels based on the provided
    /// size of a cell and number of cells in that dimension.
    /// Returns None for the Automatic variant.
    pub fn to_pixels(&self, cell_size: usize, num_cells: usize) -> Option<usize> {
        match self {
            ITermDimension::Automatic => None,
            ITermDimension::Cells(n) => Some((*n).max(0) as usize * cell_size),
            ITermDimension::Pixels(n) => Some((*n).max(0) as usize),
            ITermDimension::Percent(n) => Some(
                (((*n).max(0).min(100) as f32 / 100.0) * num_cells as f32 * cell_size as f32)
                    as usize,
            ),
        }
    }
}

impl ITermProprietary {
    #[allow(clippy::cyclomatic_complexity, clippy::cognitive_complexity)]
    fn parse(osc: &[&[u8]]) -> Result<Self> {
        // iTerm has a number of different styles of OSC parameter
        // encodings, which makes this section of code a bit gnarly.
        ensure!(osc.len() > 1, "not enough args");

        let param = String::from_utf8_lossy(osc[1]);

        let mut iter = param.splitn(2, '=');
        let keyword = iter.next().ok_or_else(|| format!("bad params"))?;
        let p1 = iter.next();

        macro_rules! single {
            ($variant:ident, $text:expr) => {
                if osc.len() == 2 && keyword == $text && p1.is_none() {
                    return Ok(ITermProprietary::$variant);
                }
            };
        }

        macro_rules! one_str {
            ($variant:ident, $text:expr) => {
                if osc.len() == 2 && keyword == $text {
                    if let Some(p1) = p1 {
                        return Ok(ITermProprietary::$variant(p1.into()));
                    }
                }
            };
        }
        macro_rules! const_arg {
            ($variant:ident, $text:expr, $value:expr, $res:expr) => {
                if osc.len() == 2 && keyword == $text {
                    if let Some(p1) = p1 {
                        if p1 == $value {
                            return Ok(ITermProprietary::$variant($res));
                        }
                    }
                }
            };
        }

        single!(SetMark, "SetMark");
        single!(StealFocus, "StealFocus");
        single!(ClearScrollback, "ClearScrollback");
        single!(EndCopy, "EndCopy");
        single!(RequestCellSize, "ReportCellSize");
        const_arg!(HighlightCursorLine, "HighlightCursorLine", "yes", true);
        const_arg!(HighlightCursorLine, "HighlightCursorLine", "no", false);
        one_str!(CurrentDir, "CurrentDir");
        one_str!(SetProfile, "SetProfile");
        one_str!(CopyToClipboard, "CopyToClipboard");

        let p1_empty = match p1 {
            Some(p1) if p1 == "" => true,
            None => true,
            _ => false,
        };

        if osc.len() == 3 && keyword == "Copy" && p1_empty {
            return Ok(ITermProprietary::Copy(String::from_utf8(base64_decode(
                osc[2],
            )?)?));
        }
        if osc.len() == 3 && keyword == "SetBadgeFormat" && p1_empty {
            return Ok(ITermProprietary::SetBadgeFormat(String::from_utf8(
                base64_decode(osc[2])?,
            )?));
        }

        if osc.len() == 3 && keyword == "ReportCellSize" && p1.is_some() {
            if let Some(p1) = p1 {
                return Ok(ITermProprietary::ReportCellSize {
                    height_pixels: NotNan::new(p1.parse()?).map_err(not_nan_err)?,
                    width_pixels: NotNan::new(String::from_utf8_lossy(osc[2]).parse()?)
                        .map_err(not_nan_err)?,
                    scale: None,
                });
            }
        }
        if osc.len() == 4 && keyword == "ReportCellSize" && p1.is_some() {
            if let Some(p1) = p1 {
                return Ok(ITermProprietary::ReportCellSize {
                    height_pixels: NotNan::new(p1.parse()?).map_err(not_nan_err)?,
                    width_pixels: NotNan::new(String::from_utf8_lossy(osc[2]).parse()?)
                        .map_err(not_nan_err)?,
                    scale: Some(
                        NotNan::new(String::from_utf8_lossy(osc[3]).parse()?)
                            .map_err(not_nan_err)?,
                    ),
                });
            }
        }

        if osc.len() == 2 && keyword == "SetUserVar" {
            if let Some(p1) = p1 {
                let mut iter = p1.splitn(2, '=');
                let p1 = iter.next();
                let p2 = iter.next();

                if let (Some(k), Some(v)) = (p1, p2) {
                    return Ok(ITermProprietary::SetUserVar {
                        name: k.to_string(),
                        value: String::from_utf8(base64_decode(v)?)?,
                    });
                }
            }
        }

        if osc.len() == 2 && keyword == "UnicodeVersion" {
            if let Some(p1) = p1 {
                let mut iter = p1.splitn(2, ' ');
                let keyword = iter.next();
                let label = iter.next();

                if let Some("push") = keyword {
                    return Ok(ITermProprietary::UnicodeVersion(
                        ITermUnicodeVersionOp::Push(label.map(|s| s.to_string())),
                    ));
                }
                if let Some("pop") = keyword {
                    return Ok(ITermProprietary::UnicodeVersion(
                        ITermUnicodeVersionOp::Pop(label.map(|s| s.to_string())),
                    ));
                }

                if let Ok(n) = p1.parse::<u8>() {
                    return Ok(ITermProprietary::UnicodeVersion(
                        ITermUnicodeVersionOp::Set(n),
                    ));
                }
            }
        }

        if keyword == "File" {
            return Ok(ITermProprietary::File(Box::new(ITermFileData::parse(osc)?)));
        }

        bail!("ITermProprietary {:?}", osc);
    }
}

/// base64::encode is deprecated, so make a less frustrating helper
pub(crate) fn base64_encode<T: AsRef<[u8]>>(s: T) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

/// base64::decode is deprecated, so make a less frustrating helper
pub(crate) fn base64_decode<T: AsRef<[u8]>>(s: T) -> Result<Vec<u8>> {
    use base64::engine::{GeneralPurpose, GeneralPurposeConfig};
    GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
    )
    .decode(s)
    .map_err(|err| crate::format_err!("base64_decode: {:#}", err))
}

impl Display for ITermProprietary {
    fn fmt(&self, f: &mut Formatter) -> FmtResult {
        write!(f, "1337;")?;
        use self::ITermProprietary::*;
        match self {
            SetMark => write!(f, "SetMark")?,
            StealFocus => write!(f, "StealFocus")?,
            ClearScrollback => write!(f, "ClearScrollback")?,
            CurrentDir(s) => write!(f, "CurrentDir={}", s)?,
            SetProfile(s) => write!(f, "SetProfile={}", s)?,
            CopyToClipboard(s) => write!(f, "CopyToClipboard={}", s)?,
            EndCopy => write!(f, "EndCopy")?,
            HighlightCursorLine(yes) => {
                write!(f, "HighlightCursorLine={}", if *yes { "yes" } else { "no" })?
            }
            RequestCellSize => write!(f, "ReportCellSize")?,
            ReportCellSize {
                height_pixels,
                width_pixels,
                scale: None,
            } => write!(f, "ReportCellSize={height_pixels:.1};{width_pixels:.1}")?,
            ReportCellSize {
                height_pixels,
                width_pixels,
                scale: Some(scale),
            } => write!(
                f,
                "ReportCellSize={height_pixels:.1};{width_pixels:.1};{scale:.1}",
            )?,
            Copy(s) => write!(f, "Copy=;{}", base64_encode(s))?,
            ReportVariable(s) => write!(f, "ReportVariable={}", base64_encode(s))?,
            SetUserVar { name, value } => {
                write!(f, "SetUserVar={}={}", name, base64_encode(value))?
            }
            SetBadgeFormat(s) => write!(f, "SetBadgeFormat={}", base64_encode(s))?,
            File(file) => file.fmt(f)?,
            UnicodeVersion(ITermUnicodeVersionOp::Set(n)) => write!(f, "UnicodeVersion={}", n)?,
            UnicodeVersion(ITermUnicodeVersionOp::Push(Some(label))) => {
                write!(f, "UnicodeVersion=push {}", label)?
            }
            UnicodeVersion(ITermUnicodeVersionOp::Push(None)) => write!(f, "UnicodeVersion=push")?,
            UnicodeVersion(ITermUnicodeVersionOp::Pop(Some(label))) => {
                write!(f, "UnicodeVersion=pop {}", label)?
            }
            UnicodeVersion(ITermUnicodeVersionOp::Pop(None)) => write!(f, "UnicodeVersion=pop")?,
        }
        Ok(())
    }
}

fn not_nan_err(err: ordered_float::FloatIsNan) -> crate::Error {
    format_err!("{:#}", err)
}

#[cfg(test)]
mod test {
    use super::*;

    fn encode(osc: &OperatingSystemCommand) -> String {
        format!("{}", osc)
    }

    fn parse(osc: &[&str], expected: &str) -> OperatingSystemCommand {
        let mut v = Vec::new();
        for s in osc {
            v.push(s.as_bytes());
        }
        let result = OperatingSystemCommand::parse(&v);

        assert_eq!(encode(&result), expected);

        result
    }

    #[test]
    fn reset_colors() {
        assert_eq!(
            parse(&["104"], "\x1b]104\x1b\\"),
            OperatingSystemCommand::ResetColors(vec![])
        );
        assert_eq!(
            parse(&["104", ""], "\x1b]104\x1b\\"),
            OperatingSystemCommand::ResetColors(vec![])
        );
        assert_eq!(
            parse(&["104", "1"], "\x1b]104;1\x1b\\"),
            OperatingSystemCommand::ResetColors(vec![1])
        );
        assert_eq!(
            parse(&["112"], "\x1b]112\x1b\\"),
            OperatingSystemCommand::ResetDynamicColor(DynamicColorNumber::TextCursorColor)
        );
    }

    #[test]
    fn title() {
        assert_eq!(
            parse(&["0", "hello"], "\x1b]0;hello\x1b\\"),
            OperatingSystemCommand::SetIconNameAndWindowTitle("hello".into())
        );

        assert_eq!(
            parse(&["0", "hello \u{1f915}"], "\x1b]0;hello \u{1f915}\x1b\\"),
            OperatingSystemCommand::SetIconNameAndWindowTitle("hello \u{1f915}".into())
        );

        assert_eq!(
            parse(
                &["0", "hello \u{1f915}", " world"],
                "\x1b]0;hello \u{1f915}; world\x1b\\"
            ),
            OperatingSystemCommand::SetIconNameAndWindowTitle("hello \u{1f915}; world".into())
        );

        // Missing title parameter
        assert_eq!(
            parse(&["0"], "\x1b]0\x1b\\"),
            OperatingSystemCommand::Unspecified(vec![b"0".to_vec()])
        );

        // parsing legacy sun OSC; why bother? This format is used in response
        // to the CSI ReportWindowTitle sequence
        assert_eq!(
            parse(&["lhello"], "\x1b]lhello\x1b\\"),
            OperatingSystemCommand::SetWindowTitleSun("hello".into())
        );
    }

    #[test]
    fn hyperlink() {
        assert_eq!(
            parse(
                &["8", "id=foo", "http://example.com"],
                "\x1b]8;id=foo;http://example.com\x1b\\"
            ),
            OperatingSystemCommand::SetHyperlink(Some(Hyperlink::new_with_id(
                "http://example.com",
                "foo"
            )))
        );

        assert_eq!(
            parse(&["8", "", ""], "\x1b]8;;\x1b\\"),
            OperatingSystemCommand::SetHyperlink(None)
        );

        // too many params
        assert_eq!(
            parse(&["8", "1", "2"], "\x1b]8;1;2\x1b\\"),
            OperatingSystemCommand::Unspecified(vec![b"8".to_vec(), b"1".to_vec(), b"2".to_vec()])
        );

        assert_eq!(
            Hyperlink::parse(&[b"8", b"", b"x"]).unwrap(),
            Some(Hyperlink::new("x"))
        );

        // `;` is valid in a URI, so everything after the params is the URI
        assert_eq!(
            parse(
                &["8", "", "https://example.com/a", "b", "c=d"],
                "\x1b]8;;https://example.com/a;b;c=d\x1b\\"
            ),
            OperatingSystemCommand::SetHyperlink(Some(Hyperlink::new(
                "https://example.com/a;b;c=d"
            )))
        );
        assert_eq!(
            parse(
                &["8", "id=foo", "data:text/plain", "base64,aGk="],
                "\x1b]8;id=foo;data:text/plain;base64,aGk=\x1b\\"
            ),
            OperatingSystemCommand::SetHyperlink(Some(Hyperlink::new_with_id(
                "data:text/plain;base64,aGk=",
                "foo"
            )))
        );
    }

    #[test]
    fn finalterm() {
        assert_eq!(
            parse(&["133", "L"], "\x1b]133;L\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(FinalTermSemanticPrompt::FreshLine)
        );
        assert_eq!(
            parse(&["133", "C"], "\x1b]133;C\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::MarkEndOfInputAndStartOfOutput { aid: None }
            )
        );

        assert_eq!(
            parse(&["133", "C", "aid=123"], "\x1b]133;C;aid=123\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::MarkEndOfInputAndStartOfOutput {
                    aid: Some("123".to_string())
                }
            )
        );

        assert_eq!(
            parse(&["133", "D", "1"], "\x1b]133;D;1\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::CommandStatus {
                    status: 1,
                    aid: None
                }
            )
        );

        assert_eq!(
            parse(&["133", "D", "0"], "\x1b]133;D;0\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::CommandStatus {
                    status: 0,
                    aid: None
                }
            )
        );

        assert_eq!(
            parse(
                &["133", "D", "0", "aid=23"],
                "\x1b]133;D;0;err=0;aid=23\x1b\\"
            ),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::CommandStatus {
                    status: 0,
                    aid: Some("23".to_owned())
                }
            )
        );

        assert_eq!(
            parse(
                &["133", "D", "1", "aid=23"],
                "\x1b]133;D;1;err=1;aid=23\x1b\\"
            ),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::CommandStatus {
                    status: 1,
                    aid: Some("23".to_owned())
                }
            )
        );

        assert_eq!(
            parse(&["133", "P"], "\x1b]133;P;k=i\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(FinalTermSemanticPrompt::StartPrompt(
                FinalTermPromptKind::Initial,
                None
            ))
        );

        assert_eq!(
            parse(&["133", "P", "k=i"], "\x1b]133;P;k=i\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(FinalTermSemanticPrompt::StartPrompt(
                FinalTermPromptKind::Initial,
                None
            ))
        );

        assert_eq!(
            parse(&["133", "P", "k=r"], "\x1b]133;P;k=r\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(FinalTermSemanticPrompt::StartPrompt(
                FinalTermPromptKind::RightSide,
                None
            ))
        );

        assert_eq!(
            parse(&["133", "P", "k=c"], "\x1b]133;P;k=c\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(FinalTermSemanticPrompt::StartPrompt(
                FinalTermPromptKind::Continuation,
                None
            ))
        );
        assert_eq!(
            parse(&["133", "P", "k=s"], "\x1b]133;P;k=s\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(FinalTermSemanticPrompt::StartPrompt(
                FinalTermPromptKind::Secondary,
                None
            ))
        );

        assert_eq!(
            parse(
                &["133", "P", "k=i", "redraw=1"],
                "\x1b]133;P;k=i;redraw=1\x1b\\"
            ),
            OperatingSystemCommand::FinalTermSemanticPrompt(FinalTermSemanticPrompt::StartPrompt(
                FinalTermPromptKind::Initial,
                Some(true)
            ))
        );

        assert_eq!(
            parse(&["133", "B"], "\x1b]133;B\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::MarkEndOfPromptAndStartOfInputUntilNextMarker
            ),
        );

        assert_eq!(
            parse(&["133", "I"], "\x1b]133;I\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::MarkEndOfPromptAndStartOfInputUntilEndOfLine
            ),
        );

        assert_eq!(
            parse(&["133", "N"], "\x1b]133;N\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::MarkEndOfCommandWithFreshLine {
                    aid: None,
                    cl: None,
                }
            ),
        );

        assert_eq!(
            parse(&["133", "N", "aid=12"], "\x1b]133;N;aid=12\x1b\\"),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::MarkEndOfCommandWithFreshLine {
                    aid: Some("12".to_owned()),
                    cl: None,
                }
            ),
        );

        assert_eq!(
            parse(
                &["133", "N", "aid=12", "cl=line"],
                "\x1b]133;N;aid=12;cl=line\x1b\\"
            ),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::MarkEndOfCommandWithFreshLine {
                    aid: Some("12".to_owned()),
                    cl: Some(FinalTermClick::Line),
                }
            ),
        );

        assert_eq!(
            parse(
                &["133", "N", "aid=12", "cl=m"],
                "\x1b]133;N;aid=12;cl=m\x1b\\"
            ),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::MarkEndOfCommandWithFreshLine {
                    aid: Some("12".to_owned()),
                    cl: Some(FinalTermClick::MultipleLine),
                }
            ),
        );

        assert_eq!(
            parse(
                &["133", "N", "aid=12", "cl=v"],
                "\x1b]133;N;aid=12;cl=v\x1b\\"
            ),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::MarkEndOfCommandWithFreshLine {
                    aid: Some("12".to_owned()),
                    cl: Some(FinalTermClick::ConservativeVertical),
                }
            ),
        );
        assert_eq!(
            parse(
                &["133", "N", "aid=12", "cl=w"],
                "\x1b]133;N;aid=12;cl=w\x1b\\"
            ),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::MarkEndOfCommandWithFreshLine {
                    aid: Some("12".to_owned()),
                    cl: Some(FinalTermClick::SmartVertical),
                }
            ),
        );

        assert_eq!(
            parse(
                &["133", "A", "aid=12", "cl=w"],
                "\x1b]133;A;aid=12;cl=w\x1b\\"
            ),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::FreshLineAndStartPrompt {
                    aid: Some("12".to_owned()),
                    cl: Some(FinalTermClick::SmartVertical),
                    redraw: true,
                }
            ),
        );

        assert_eq!(
            parse(
                &["133", "A", "aid=12", "redraw=0"],
                "\x1b]133;A;aid=12;redraw=0\x1b\\"
            ),
            OperatingSystemCommand::FinalTermSemanticPrompt(
                FinalTermSemanticPrompt::FreshLineAndStartPrompt {
                    aid: Some("12".to_owned()),
                    cl: None,
                    redraw: false,
                }
            ),
        );
    }

    #[test]
    fn rxvt() {
        assert_eq!(
            parse(
                &["777", "notify", "alert user", "the tea is ready"],
                "\x1b]777;notify;alert user;the tea is ready\x1b\\"
            ),
            OperatingSystemCommand::RxvtExtension(vec![
                "notify".into(),
                "alert user".into(),
                "the tea is ready".into()
            ]),
        )
    }

    #[test]
    fn notification_body_keeps_semicolons() {
        // iTerm2 treats everything after `9;` as the message. Splitting on `;`
        // used to make these "wrong param count" and drop the notification.
        assert_eq!(
            parse(
                &["9", "Build done", " 3 warnings"],
                "\x1b]9;Build done; 3 warnings\x1b\\"
            ),
            OperatingSystemCommand::SystemNotification("Build done; 3 warnings".into())
        );
        // ConEmu's numbered OSC 9 commands (9;9 is the working directory) are
        // not notifications.
        assert!(matches!(
            OperatingSystemCommand::parse(&[b"9", b"9", b"/Users/me"]),
            OperatingSystemCommand::Unspecified(_)
        ));
        assert!(matches!(
            OperatingSystemCommand::parse(&[b"9", b"4", b"7"]),
            OperatingSystemCommand::Unspecified(_)
        ));
    }

    #[test]
    fn program_status_trims_pair_whitespace() {
        assert_eq!(
            OperatingSystemCommand::parse(&[
                b"7501",
                b" state = done : app = claude-code : msg = SGk= "
            ]),
            OperatingSystemCommand::parse(&[b"7501", b"state=done:app=claude-code:msg=SGk="])
        );
    }

    #[test]
    fn program_status_skips_malformed_optional_pairs() {
        for body in [
            "state=done:app=bad@name",
            "state=done:app=claude code",
            "state=done:msg=!!!",
            "state=done:kind=bad@kind",
            "state=done:progress=4@0",
            "state=done:title=!!!",
            "state=done:id=bad@id",
            "state=done:state=bad@state",
        ] {
            assert_eq!(
                OperatingSystemCommand::parse(&[b"7501", body.as_bytes()]),
                OperatingSystemCommand::parse(&[b"7501", b"state=done"]),
                "{body}"
            );
        }
        assert_eq!(
            OperatingSystemCommand::parse(&[b"7501", b"state=done:app=claude-code:app=bad@name"]),
            OperatingSystemCommand::parse(&[b"7501", b"state=done:app=claude-code"])
        );
    }

    #[test]
    fn program_status() {
        assert_eq!(
            parse(&["7501", "?"], "\x1b]7501;?\x1b\\"),
            OperatingSystemCommand::ProgramStatus(ProgramStatus::Query)
        );
        // Unknown keys and malformed pairs are skipped, the last repeated
        // key wins, and base64 padding is optional.
        assert_eq!(
            parse(
                &[
                    "7501",
                    "state=working:junk:future=1:state=blocked:app=claude-code:kind=question:progress=40:msg=SGk"
                ],
                "\x1b]7501;state=blocked:app=claude-code:kind=question:progress=40:msg=SGk=\x1b\\"
            ),
            OperatingSystemCommand::ProgramStatus(ProgramStatus::Report(ProgramStatusReport {
                state: ProgramState::Blocked,
                id: None,
                app: Some("claude-code".into()),
                kind: Some(ProgramBlockedKind::Question),
                progress: Some(40),
                title: None,
                msg: Some("Hi".into()),
            }))
        );
        // kind only belongs to blocked.
        assert_eq!(
            parse(
                &["7501", "state=done:id=build/test:kind=auth"],
                "\x1b]7501;state=done:id=build/test\x1b\\"
            ),
            OperatingSystemCommand::ProgramStatus(ProgramStatus::Report(ProgramStatusReport {
                state: ProgramState::Done,
                id: Some("build/test".into()),
                app: None,
                kind: None,
                progress: None,
                title: None,
                msg: None,
            }))
        );

        let rejected = |body: &str| {
            matches!(
                OperatingSystemCommand::parse(&[b"7501", body.as_bytes()]),
                OperatingSystemCommand::Unspecified(_)
            )
        };
        // No state, or one this version does not know.
        assert!(rejected("app=claude-code"));
        assert!(rejected("state=sleeping"));
        // A control character ("a\x1bb") or broken base64 in the text.
        assert!(rejected("state=done:msg=YRti"));
        assert!(rejected("state=done:msg=A"));
        // Structurally invalid names or reports over the limits.
        assert!(rejected(&format!("state=done:app={}", "a".repeat(33))));
        assert!(rejected("state=done:id=a//b"));
        assert!(rejected(&format!("state=done:id={}", ["a"; 9].join("/"))));
        assert!(rejected(&format!("state=done:msg={}", "QUFB".repeat(684))));
        // A `;` makes a second parameter, which the protocol never produces.
        assert!(matches!(
            OperatingSystemCommand::parse(&[b"7501", b"state=done", b"x"]),
            OperatingSystemCommand::Unspecified(_)
        ));

        // Bidi overrides are removed from displayed text ("a\u{202e}b").
        assert!(matches!(
            OperatingSystemCommand::parse(&[b"7501", b"state=done:title=YeKArmI"]),
            OperatingSystemCommand::ProgramStatus(ProgramStatus::Report(ProgramStatusReport {
                title: Some(ref title),
                ..
            })) if title == "ab"
        ));
    }

    #[test]
    fn program_resume_valid_spec_examples_and_round_trip() {
        // Reserved query `?` parses as Query and round-trips.
        assert_eq!(
            parse(&["7577", "?"], "\x1b]7577;?\x1b\\"),
            OperatingSystemCommand::ProgramResume(ProgramResume::Query)
        );

        // Spec example 1: Neovim report
        let nvim_body = "pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b";
        let nvim = parse(
            &["7577", nvim_body],
            &format!("\x1b]7577;{nvim_body}\x1b\\"),
        );
        let OperatingSystemCommand::ProgramResume(ProgramResume::Packet(pkt)) = nvim else {
            panic!("expected ProgramResume packet");
        };
        assert_eq!(pkt.time, Some(1795543200));
        assert_eq!(pkt.owner_pid, Some(74877));
        let report = pkt.report.expect("valid nvim report");
        assert_eq!(
            report,
            ProgramResumeReport {
                pid: 74877,
                time: 1795543200,
                action: ProgramResumeAction::Resume {
                    argv: vec![
                        "nvim".into(),
                        "-S".into(),
                        "/home/user/.local/state/nvim/sessions/8f2c1d.vim".into(),
                    ],
                    cwd: None,
                },
            }
        );
        assert_eq!(report.encode_signed_body(), pkt.signed_body);

        // Spec example 2: Neovim clear
        let clear_body = "pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93";
        let clear = parse(
            &["7577", clear_body],
            &format!("\x1b]7577;{clear_body}\x1b\\"),
        );
        let OperatingSystemCommand::ProgramResume(ProgramResume::Packet(pkt)) = clear else {
            panic!("expected clear packet");
        };
        assert_eq!(
            pkt.report,
            Ok(ProgramResumeReport {
                pid: 74877,
                time: 1795543200,
                action: ProgramResumeAction::Clear,
            })
        );
        assert_eq!(pkt.report.unwrap().encode_signed_body(), pkt.signed_body);

        // Spec example 3: lazygit with cwd
        let lg_body = "pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1";
        let lg = parse(&["7577", lg_body], &format!("\x1b]7577;{lg_body}\x1b\\"));
        let OperatingSystemCommand::ProgramResume(ProgramResume::Packet(pkt)) = lg else {
            panic!("expected lazygit packet");
        };
        assert_eq!(
            pkt.report,
            Ok(ProgramResumeReport {
                pid: 74877,
                time: 1795543200,
                action: ProgramResumeAction::Resume {
                    argv: vec!["lazygit".into()],
                    cwd: Some("/home/user/src/project".into()),
                },
            })
        );

        // Spec example 4: wrapper script, unpadded base64, empty non-first arg, unknown key, supported need
        let mac = "a".repeat(64);
        let body = format!(
            "time=1795543200:future=abc:need=argv,cwd:argv=bnZpbQ,,LVM:cwd=L3RtcA:pid=90412:mac={mac}"
        );
        let OperatingSystemCommand::ProgramResume(ProgramResume::Packet(pkt)) =
            OperatingSystemCommand::parse(&[b"7577", body.as_bytes()])
        else {
            panic!("expected packet");
        };
        assert_eq!(
            pkt.report,
            Ok(ProgramResumeReport {
                pid: 90412,
                time: 1795543200,
                action: ProgramResumeAction::Resume {
                    argv: vec!["nvim".into(), "".into(), "-S".into()],
                    cwd: Some("/tmp".into()),
                },
            })
        );
    }

    #[test]
    fn program_resume_ignored_and_rejected_cases() {
        let mac = "a".repeat(64);

        // Ignored at framing level (become Unspecified so mux never touches records):
        // - no mac
        // - mac not last
        // - uppercase hex in mac
        // - short mac
        // - extra `;` parameter
        // - over max sequence length
        for bad in [
            "pid=74877:time=1795543200:argv=bnZpbQ==".to_string(),
            format!("mac={mac}:pid=74877:time=1795543200:argv=bnZpbQ=="),
            format!(
                "pid=74877:time=1795543200:argv=bnZpbQ==:mac={}",
                "A".repeat(64)
            ),
            "pid=74877:time=1795543200:argv=bnZpbQ==:mac=deadbeef".to_string(),
            format!(":mac={mac}"),
            format!(
                "pid=74877:time=1795543200:argv={}:mac={mac}",
                "QUFB".repeat(5000)
            ),
        ] {
            assert!(
                matches!(
                    OperatingSystemCommand::parse(&[b"7577", bad.as_bytes()]),
                    OperatingSystemCommand::Unspecified(_)
                ),
                "expected Unspecified for {bad}"
            );
        }
        assert!(matches!(
            OperatingSystemCommand::parse(&[
                b"7577",
                format!("pid=74877:time=1795543200:argv=bnZpbQ==:mac={mac}").as_bytes(),
                b"extra"
            ]),
            OperatingSystemCommand::Unspecified(_)
        ));

        // Framed packet with missing or unrepresentable time -> time is None (ignored by mux)
        for no_time in [
            format!("pid=74877:argv=bnZpbQ==:mac={mac}"),
            format!("pid=74877:time=0:argv=bnZpbQ==:mac={mac}"),
            format!("pid=74877:time=99999999999999999999999:argv=bnZpbQ==:mac={mac}"),
            format!("pid=74877:time=0123:argv=bnZpbQ==:mac={mac}"),
        ] {
            let OperatingSystemCommand::ProgramResume(ProgramResume::Packet(pkt)) =
                OperatingSystemCommand::parse(&[b"7577", no_time.as_bytes()])
            else {
                panic!("expected packet for {no_time}");
            };
            assert_eq!(pkt.time, None, "expected no usable time for {no_time}");
        }

        // Authenticated semantic rejections (preserve owner_pid so mux clears its records):
        let expect_reject = |body: &str, expected: ProgramResumeRejectReason| {
            let full = format!("{body}:mac={mac}");
            let OperatingSystemCommand::ProgramResume(ProgramResume::Packet(pkt)) =
                OperatingSystemCommand::parse(&[b"7577", full.as_bytes()])
            else {
                panic!("expected packet for {body}");
            };
            assert_eq!(pkt.owner_pid, Some(74877), "owner_pid for {body}");
            assert_eq!(pkt.report, Err(expected), "reason for {body}");
        };

        // Spec invalid reports table:
        expect_reject(
            "pid=74877:time=1795543200:argv=Li9ydW4uc2g=", // ./run.sh
            ProgramResumeRejectReason::InvalidArgv,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=bnZpbQ==:clear=1",
            ProgramResumeRejectReason::ConflictingAction,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=bnZpbQ==:cwd=cHJvamVjdA==", // project
            ProgramResumeRejectReason::InvalidCwd,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=bnZpbQ==:need=later",
            ProgramResumeRejectReason::UnsupportedNeed,
        );

        // Additional strict rules:
        expect_reject(
            "pid=74877:time=1795543200:argv=",
            ProgramResumeRejectReason::InvalidArgv,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=,LVM=", // empty first arg
            ProgramResumeRejectReason::InvalidArgv,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=LW52aW0=", // -nvim
            ProgramResumeRejectReason::InvalidArgv,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=Lg==", // .
            ProgramResumeRejectReason::InvalidArgv,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=Li4=", // ..
            ProgramResumeRejectReason::InvalidArgv,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=Lw==", // /
            ProgramResumeRejectReason::InvalidArgv,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=L3Vzci9iaW4v", // /usr/bin/
            ProgramResumeRejectReason::InvalidArgv,
        );
        expect_reject(
            "pid=74877:time=1795543200:clear=0",
            ProgramResumeRejectReason::InvalidClear,
        );
        expect_reject(
            "pid=74877:time=1795543200",
            ProgramResumeRejectReason::MissingAction,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=bnZpbQ==:argv=bGF6eWdpdA==",
            ProgramResumeRejectReason::DuplicateKey,
        );
        expect_reject(
            "pid=74877:time=1795543200:mac=1234:argv=bnZpbQ==",
            ProgramResumeRejectReason::DuplicateKey,
        );
        expect_reject(
            "pid=74877:time=1795543200:badpair:argv=bnZpbQ==",
            ProgramResumeRejectReason::MalformedPair,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=YQ=", // wrong base64 padding (1 = instead of ==)
            ProgramResumeRejectReason::InvalidBase64,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=bnZpbQ==,YRti", // contains ESC (0x1b)
            ProgramResumeRejectReason::ControlCharacter,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=bnZpbQ==,YQo=", // contains newline (0x0a)
            ProgramResumeRejectReason::ControlCharacter,
        );
        expect_reject(
            "pid=74877:time=1795543200:argv=bnZpbQ==,/w==", // invalid UTF-8 (0xff)
            ProgramResumeRejectReason::InvalidUtf8,
        );
        expect_reject(
            &format!(
                "pid=74877:time=1795543200:argv={}",
                vec!["YQ=="; PROGRAM_RESUME_MAX_ARGV + 1].join(",")
            ),
            ProgramResumeRejectReason::TooManyArgs,
        );
    }

    #[test]
    fn conemu() {
        assert_eq!(
            parse(&["9", "4", "1", "42"], "\x1b]9;4;1;42\x1b\\"),
            OperatingSystemCommand::ConEmuProgress(Progress::SetPercentage(42))
        );
        assert_eq!(
            parse(&["9", "4", "2", "64"], "\x1b]9;4;2;64\x1b\\"),
            OperatingSystemCommand::ConEmuProgress(Progress::SetError(64))
        );
        assert_eq!(
            parse(&["9", "4", "3"], "\x1b]9;4;3\x1b\\"),
            OperatingSystemCommand::ConEmuProgress(Progress::SetIndeterminate)
        );
        assert_eq!(
            parse(&["9", "4", "4"], "\x1b]9;4;4\x1b\\"),
            OperatingSystemCommand::ConEmuProgress(Progress::Paused)
        );
    }

    #[test]
    fn iterm() {
        assert_eq!(
            parse(&["1337", "SetMark"], "\x1b]1337;SetMark\x1b\\"),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::SetMark)
        );

        assert_eq!(
            parse(
                &["1337", "CurrentDir=woot"],
                "\x1b]1337;CurrentDir=woot\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::CurrentDir("woot".into()))
        );

        assert_eq!(
            parse(
                &["1337", "HighlightCursorLine=yes"],
                "\x1b]1337;HighlightCursorLine=yes\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::HighlightCursorLine(true))
        );

        assert_eq!(
            parse(
                &["1337", "Copy=", "aGVsbG8="],
                "\x1b]1337;Copy=;aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::Copy("hello".into()))
        );

        assert_eq!(
            parse(
                &["1337", "SetUserVar=foo=aGVsbG8="],
                "\x1b]1337;SetUserVar=foo=aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::SetUserVar {
                name: "foo".into(),
                value: "hello".into()
            })
        );

        assert_eq!(
            parse(
                &["1337", "SetBadgeFormat=", "aGVsbG8="],
                "\x1b]1337;SetBadgeFormat=aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::SetBadgeFormat(
                "hello".into()
            ))
        );

        assert_eq!(
            parse(
                &["1337", "ReportCellSize=12.0", "15.5"],
                "\x1b]1337;ReportCellSize=12.0;15.5\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::ReportCellSize {
                height_pixels: NotNan::new(12.0).unwrap(),
                width_pixels: NotNan::new(15.5).unwrap(),
                scale: None,
            })
        );

        assert_eq!(
            parse(
                &["1337", "ReportCellSize=12.0", "15.5", "2.0"],
                "\x1b]1337;ReportCellSize=12.0;15.5;2.0\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::ReportCellSize {
                height_pixels: NotNan::new(12.0).unwrap(),
                width_pixels: NotNan::new(15.5).unwrap(),
                scale: Some(NotNan::new(2.0).unwrap()),
            })
        );

        assert_eq!(
            parse(
                &["1337", "File=:aGVsbG8="],
                "\x1b]1337;File=:aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::File(Box::new(
                ITermFileData {
                    name: None,
                    size: None,
                    width: ITermDimension::Automatic,
                    height: ITermDimension::Automatic,
                    preserve_aspect_ratio: true,
                    inline: false,
                    do_not_move_cursor: false,
                    data: b"hello".to_vec(),
                }
            )))
        );

        assert_eq!(
            parse(
                &["1337", "File=name=bXluYW1l:aGVsbG8="],
                "\x1b]1337;File=name=bXluYW1l:aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::File(Box::new(
                ITermFileData {
                    name: Some("myname".into()),
                    size: None,
                    width: ITermDimension::Automatic,
                    height: ITermDimension::Automatic,
                    preserve_aspect_ratio: true,
                    inline: false,
                    do_not_move_cursor: false,
                    data: b"hello".to_vec(),
                }
            )))
        );

        assert_eq!(
            parse(
                &["1337", "File=size=123", "name=bXluYW1l:aGVsbG8="],
                "\x1b]1337;File=size=123;name=bXluYW1l:aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::File(Box::new(
                ITermFileData {
                    name: Some("myname".into()),
                    size: Some(123),
                    width: ITermDimension::Automatic,
                    height: ITermDimension::Automatic,
                    preserve_aspect_ratio: true,
                    inline: false,
                    do_not_move_cursor: false,
                    data: b"hello".to_vec(),
                }
            )))
        );

        assert_eq!(
            parse(
                &["1337", "File=name=bXluYW1l", "size=234:aGVsbG8="],
                "\x1b]1337;File=size=234;name=bXluYW1l:aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::File(Box::new(
                ITermFileData {
                    name: Some("myname".into()),
                    size: Some(234),
                    width: ITermDimension::Automatic,
                    height: ITermDimension::Automatic,
                    preserve_aspect_ratio: true,
                    inline: false,
                    do_not_move_cursor: false,
                    data: b"hello".to_vec(),
                }
            )))
        );

        assert_eq!(
            parse(
                &[
                    "1337",
                    "File=name=bXluYW1l",
                    "width=auto",
                    "size=234:aGVsbG8="
                ],
                "\x1b]1337;File=size=234;name=bXluYW1l:aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::File(Box::new(
                ITermFileData {
                    name: Some("myname".into()),
                    size: Some(234),
                    width: ITermDimension::Automatic,
                    height: ITermDimension::Automatic,
                    preserve_aspect_ratio: true,
                    inline: false,
                    do_not_move_cursor: false,
                    data: b"hello".to_vec(),
                }
            )))
        );

        assert_eq!(
            parse(
                &["1337", "File=name=bXluYW1l", "width=5", "size=234:aGVsbG8="],
                "\x1b]1337;File=size=234;name=bXluYW1l;width=5:aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::File(Box::new(
                ITermFileData {
                    name: Some("myname".into()),
                    size: Some(234),
                    width: ITermDimension::Cells(5),
                    height: ITermDimension::Automatic,
                    preserve_aspect_ratio: true,
                    inline: false,
                    do_not_move_cursor: false,
                    data: b"hello".to_vec(),
                }
            )))
        );

        assert_eq!(
            parse(
                &[
                    "1337",
                    "File=name=bXluYW1l",
                    "width=5",
                    "height=10%",
                    "size=234:aGVsbG8="
                ],
                "\x1b]1337;File=size=234;name=bXluYW1l;width=5;height=10%:aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::File(Box::new(
                ITermFileData {
                    name: Some("myname".into()),
                    size: Some(234),
                    width: ITermDimension::Cells(5),
                    height: ITermDimension::Percent(10),
                    preserve_aspect_ratio: true,
                    inline: false,
                    do_not_move_cursor: false,
                    data: b"hello".to_vec(),
                }
            )))
        );

        assert_eq!(
            parse(
                &[
                    "1337",
                    "File=name=bXluYW1l",
                    "preserveAspectRatio=0",
                    "width=5",
                    "inline=1",
                    "height=10px",
                    "size=234:aGVsbG8="
                ],
                "\x1b]1337;File=size=234;name=bXluYW1l;width=5;height=10px;preserveAspectRatio=0;inline=1:aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::File(Box::new(
                ITermFileData {
                    name: Some("myname".into()),
                    size: Some(234),
                    width: ITermDimension::Cells(5),
                    height: ITermDimension::Pixels(10),
                    preserve_aspect_ratio: false,
                    inline: true,
                    do_not_move_cursor: false,
                    data: b"hello".to_vec(),
                }
            )))
        );

        assert_eq!(
            parse(
                &[
                    "1337",
                    "File=name=bXluYW1l",
                    "preserveAspectRatio=0",
                    "width=5",
                    "inline=1",
                    "doNotMoveCursor=1",
                    "height=10px",
                    "size=234:aGVsbG8="
                ],
                "\x1b]1337;File=size=234;name=bXluYW1l;width=5;height=10px;preserveAspectRatio=0;inline=1;doNotMoveCursor=1:aGVsbG8=\x1b\\"
            ),
            OperatingSystemCommand::ITermProprietary(ITermProprietary::File(Box::new(
                ITermFileData {
                    name: Some("myname".into()),
                    size: Some(234),
                    width: ITermDimension::Cells(5),
                    height: ITermDimension::Pixels(10),
                    preserve_aspect_ratio: false,
                    inline: true,
                    do_not_move_cursor: true,
                    data: b"hello".to_vec(),
                }
            )))
        );
    }

    /// Tiny deterministic PRNG (SplitMix64) so property tests stay no_std,
    /// zero-dependency, fast, and 100% reproducible.
    struct Rng(u64);

    impl Rng {
        fn new(seed: u64) -> Self {
            Self(seed)
        }

        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn gen_range(&mut self, upper: usize) -> usize {
            (self.next_u64() as usize) % upper
        }

        fn gen_bool(&mut self) -> bool {
            self.next_u64() & 1 == 1
        }
    }

    fn normalize_actions(actions: Vec<crate::Action>) -> Vec<crate::Action> {
        let mut out = Vec::with_capacity(actions.len());
        for action in actions {
            match action {
                crate::Action::PrintString(s) => {
                    for c in s.chars() {
                        crate::Action::Print(c).append_to(&mut out);
                    }
                }
                other => other.append_to(&mut out),
            }
        }
        out
    }

    #[test]
    fn prop_parser_chunk_invariance_and_no_panic() {
        use crate::parser::Parser;

        let mut rng = Rng::new(0x7577_7501_1330_0001);
        let alphabet: &[&[u8]] = &[
            b"\x1b]",
            b"\x1b\\",
            b"\x07",
            b"\x1b[",
            b"\x1bP",
            b"\x1b_",
            b"7501;",
            b"7577;",
            b"133;",
            b"8;;",
            b"9;4;",
            b"7;file://localhost/tmp",
            b"state=blocked:kind=permission:progress=42:msg=SGk=",
            b"pid=123:time=1795543200:argv=bnZpbQ==:mac=",
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            b"A",
            b"B",
            b"C",
            b"D;0",
            b";",
            b":",
            b"=",
            b",",
            b"?",
            b"\x00",
            b"\x1b",
            b"\x9b",
            b"\x9d",
            b"\xff\xfe",
            "中文😀\u{202e}".as_bytes(),
        ];

        for case in 0..400 {
            let mut stream = Vec::new();
            let pieces = 1 + rng.gen_range(24);
            for _ in 0..pieces {
                if rng.gen_range(4) == 0 {
                    let n = 1 + rng.gen_range(8);
                    for _ in 0..n {
                        stream.push((rng.next_u64() & 0xff) as u8);
                    }
                } else {
                    stream.extend_from_slice(alphabet[rng.gen_range(alphabet.len())]);
                }
            }

            let whole = normalize_actions(Parser::new().parse_as_vec(&stream));

            let mut byte_parser = Parser::new();
            let mut by_byte = Vec::new();
            for b in &stream {
                byte_parser.parse(&[*b], |a| by_byte.push(a));
            }
            let by_byte = normalize_actions(by_byte);
            assert_eq!(
                whole, by_byte,
                "byte-by-byte chunking diverged on case {case}"
            );

            let mut rand_parser = Parser::new();
            let mut by_rand = Vec::new();
            let mut pos = 0;
            while pos < stream.len() {
                let step = 1 + rng.gen_range((stream.len() - pos).min(13));
                rand_parser.parse(&stream[pos..pos + step], |a| by_rand.push(a));
                pos += step;
            }
            let by_rand = normalize_actions(by_rand);
            assert_eq!(whole, by_rand, "random chunking diverged on case {case}");
        }
    }

    fn has_bidi_or_control(s: &str) -> bool {
        s.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '\u{061c}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2060}'..='\u{2069}'
                        | '\u{feff}'
                )
        })
    }

    #[test]
    fn prop_osc7501_invariants_and_round_trip() {
        let mut rng = Rng::new(0x7501_cafe_babe_0002);
        let states = [
            "idle", "working", "done", "blocked", "error", "clear", "bogus",
        ];
        let kinds = ["permission", "question", "auth", "other"];
        let texts = [
            "ok",
            "build failed",
            "a\u{202e}b",
            "a\x1bb",
            "a\nb",
            "\u{200b}\u{feff}",
            "中文状态",
        ];

        for case in 0..1000 {
            let mut pairs = Vec::new();
            let num_pairs = 1 + rng.gen_range(8);
            for _ in 0..num_pairs {
                match rng.gen_range(8) {
                    0 => pairs.push(format!("state={}", states[rng.gen_range(states.len())])),
                    1 => pairs.push(format!("kind={}", kinds[rng.gen_range(kinds.len())])),
                    2 => pairs.push(format!("progress={}", rng.gen_range(140))),
                    3 => pairs.push(format!(
                        "app={}",
                        ["claude-code", "codex", "bad@name", ""][rng.gen_range(4)]
                    )),
                    4 => pairs.push(format!(
                        "id={}",
                        ["a/b", "a//b", "task-1", "a/b/c/d/e/f/g/h/i"][rng.gen_range(4)]
                    )),
                    5 => {
                        let t = texts[rng.gen_range(texts.len())];
                        let enc = base64_encode(t);
                        let enc = if rng.gen_bool() {
                            enc.trim_end_matches('=').to_string()
                        } else {
                            enc
                        };
                        pairs.push(format!("msg={enc}"));
                    }
                    6 => {
                        let t = texts[rng.gen_range(texts.len())];
                        pairs.push(format!("title={}", base64_encode(t)));
                    }
                    _ => pairs
                        .push(["unknown=1", "malformed", "state=done"][rng.gen_range(3)].into()),
                }
            }
            let body = pairs.join(":");
            let osc = OperatingSystemCommand::parse(&[b"7501", body.as_bytes()]);
            if let OperatingSystemCommand::ProgramStatus(ProgramStatus::Report(ref report)) = osc {
                if let Some(ref title) = report.title {
                    assert!(
                        !title.is_empty() && !has_bidi_or_control(title),
                        "case {case}: unsafe title {title:?}"
                    );
                }
                if let Some(ref msg) = report.msg {
                    assert!(
                        !msg.is_empty() && !has_bidi_or_control(msg),
                        "case {case}: unsafe msg {msg:?}"
                    );
                }
                if report.kind.is_some() {
                    assert_eq!(report.state, ProgramState::Blocked, "case {case}");
                }
                if let Some(p) = report.progress {
                    assert!(p <= 100, "case {case}");
                    assert!(
                        matches!(report.state, ProgramState::Working | ProgramState::Blocked),
                        "case {case}"
                    );
                }
                // Round-trip through Display must yield the exact same report.
                let encoded = format!("{osc}");
                let inner = encoded
                    .strip_prefix("\x1b]7501;")
                    .and_then(|s| s.strip_suffix("\x1b\\"))
                    .expect("formatted 7501 frame");
                let reparsed = OperatingSystemCommand::parse(&[b"7501", inner.as_bytes()]);
                assert_eq!(reparsed, osc, "case {case}: round-trip mismatch");
            }
        }
    }

    #[test]
    fn prop_osc7577_invariants_and_round_trip() {
        let mut rng = Rng::new(0x7577_dead_beef_0003);
        let mac = "a".repeat(64);
        let arg0_pool = [
            "nvim",
            "claude",
            "/opt/homebrew/bin/lazygit",
            "./run.sh",
            "../evil",
            "-flag",
            ".",
            "..",
            "/",
            "/usr/bin/",
            "",
            "bad\nbin",
            "bad\x1bbin",
        ];
        let arg_pool = [
            "-S",
            "--resume",
            "$(reboot)",
            "; rm -rf /",
            "path with spaces",
            "中文参数",
            "",
            "ctrl\x07bell",
            "ctrl\u{0085}nel",
        ];
        let cwd_pool = [
            "/Users/tw93/www/kaku",
            "/tmp/dir with space",
            "relative/path",
            "",
            "/bad\npath",
        ];

        // 1. Valid generated reports MUST round-trip identically via encode_signed_body + Display.
        for case in 0..500 {
            let pid = 1 + (rng.gen_range(99_999) as u32);
            let time = 1_700_000_000u64 + (rng.gen_range(100_000_000) as u64);
            let action = if rng.gen_range(4) == 0 {
                ProgramResumeAction::Clear
            } else {
                let good_arg0 = ["nvim", "claude", "/usr/bin/env", "/opt/homebrew/bin/nvim"]
                    [rng.gen_range(4)]
                .to_string();
                let mut argv = vec![good_arg0];
                let extra = rng.gen_range(6);
                for _ in 0..extra {
                    let a = ["", "-S", "$(uname)", "; id", "中文", "a b"][rng.gen_range(6)];
                    argv.push(a.to_string());
                }
                let cwd = if rng.gen_bool() {
                    Some(["/tmp", "/Users/tw93/www/kaku", "/var/tmp/a b"][rng.gen_range(3)].into())
                } else {
                    None
                };
                ProgramResumeAction::Resume { argv, cwd }
            };
            let report = ProgramResumeReport { pid, time, action };
            let signed_body = report.encode_signed_body();
            let full = format!("{signed_body}:mac={mac}");
            let osc = OperatingSystemCommand::parse(&[b"7577", full.as_bytes()]);
            let OperatingSystemCommand::ProgramResume(ProgramResume::Packet(ref pkt)) = osc else {
                panic!("case {case}: expected Packet for {full}");
            };
            assert_eq!(pkt.owner_pid, Some(pid));
            assert_eq!(pkt.time, Some(time));
            assert_eq!(pkt.report.as_ref(), Ok(&report), "case {case}");

            let wire = format!("{osc}");
            assert_eq!(wire, format!("\x1b]7577;{full}\x1b\\"));
        }

        // 2. Adversarial random combinations: ANY accepted report MUST satisfy every safety invariant.
        for case in 0..1000 {
            let mut pairs = Vec::new();
            let n = 1 + rng.gen_range(6);
            for _ in 0..n {
                match rng.gen_range(7) {
                    0 => pairs.push(format!("pid={}", [0, 1, 74877, 999999][rng.gen_range(4)])),
                    1 => pairs.push(format!("time={}", [0, 1795543200][rng.gen_range(2)])),
                    2 => {
                        let a0 = arg0_pool[rng.gen_range(arg0_pool.len())];
                        let mut elems = vec![if a0.is_empty() {
                            String::new()
                        } else {
                            base64_encode(a0)
                        }];
                        for _ in 0..rng.gen_range(4) {
                            let a = arg_pool[rng.gen_range(arg_pool.len())];
                            elems.push(if a.is_empty() {
                                String::new()
                            } else {
                                base64_encode(a)
                            });
                        }
                        pairs.push(format!("argv={}", elems.join(",")));
                    }
                    3 => {
                        let c = cwd_pool[rng.gen_range(cwd_pool.len())];
                        pairs.push(format!("cwd={}", base64_encode(c)));
                    }
                    4 => pairs.push(["clear=1", "clear=0", "clear="][rng.gen_range(3)].into()),
                    5 => pairs
                        .push(["need=argv,cwd", "need=future", "need="][rng.gen_range(3)].into()),
                    _ => pairs.push(["ext=1", "brokenpair", "mac=00"][rng.gen_range(3)].into()),
                }
            }
            let body = format!("{}:mac={mac}", pairs.join(":"));
            if let OperatingSystemCommand::ProgramResume(ProgramResume::Packet(pkt)) =
                OperatingSystemCommand::parse(&[b"7577", body.as_bytes()])
            {
                if let Ok(report) = pkt.report {
                    assert!(
                        report.pid > 0 && report.pid <= i32::MAX as u32,
                        "case {case}"
                    );
                    assert!(
                        report.time > 0 && report.time <= i64::MAX as u64,
                        "case {case}"
                    );
                    if let ProgramResumeAction::Resume { argv, cwd } = report.action {
                        assert!(
                            !argv.is_empty() && argv.len() <= PROGRAM_RESUME_MAX_ARGV,
                            "case {case}"
                        );
                        assert!(is_valid_program_resume_argv0(&argv[0]), "case {case}");
                        for arg in &argv {
                            assert!(is_valid_program_resume_text(arg), "case {case}");
                        }
                        if let Some(dir) = cwd {
                            assert!(is_valid_program_resume_cwd(&dir), "case {case}");
                        }
                    }
                }
            }
        }
    }
}
