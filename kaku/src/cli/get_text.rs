use anyhow::bail;
use clap::Parser;
use mux::pane::PaneId;
use serde::Serialize;
use termwiz_funcs::lines_to_escapes;
use wezterm_client::client::Client;
use wezterm_term::{ScrollbackOrVisibleRowIndex, StableRowIndex};

#[derive(Debug, Parser, Clone)]
pub struct GetText {
    /// Specify the target pane.
    /// The default is to use the current pane based on the
    /// environment variable WEZTERM_PANE.
    #[arg(long)]
    pane_id: Option<PaneId>,

    /// The starting line number.
    /// 0 is the first line of terminal screen.
    /// Negative numbers proceed backwards into the scrollback.
    /// The default value is unspecified is 0, the first line of
    /// the terminal screen.
    #[arg(long, allow_hyphen_values = true, conflicts_with = "last_command")]
    start_line: Option<ScrollbackOrVisibleRowIndex>,

    /// The ending line number.
    /// 0 is the first line of terminal screen.
    /// Negative numbers proceed backwards into the scrollback.
    /// The default value if unspecified is the bottom of the
    /// the terminal screen.
    #[arg(long, allow_hyphen_values = true, conflicts_with = "last_command")]
    end_line: Option<ScrollbackOrVisibleRowIndex>,

    /// Return only the output of the most recent command marked by OSC 133
    /// shell integration, instead of slicing by line numbers.
    #[arg(long)]
    last_command: bool,

    /// With --last-command, output JSON `{"output": "...", "exit_code": N}`
    /// including the exit status reported via OSC 133;D when available.
    #[arg(long, requires = "last_command")]
    json: bool,

    /// Include escape sequences that color and style the text.
    /// If omitted, unattributed text will be returned.
    #[arg(long)]
    escapes: bool,
}

#[derive(Serialize)]
struct LastCommandJson {
    output: String,
    exit_code: Option<i32>,
}

impl GetText {
    pub async fn run(self, client: Client) -> anyhow::Result<()> {
        let pane_id = client.resolve_pane_id(self.pane_id).await?;

        if self.last_command {
            let resp = client
                .get_last_command_output(codec::GetLastCommandOutput { pane_id })
                .await?;
            if !resp.has_semantic_zones {
                bail!(
                    "pane {} has no OSC 133 command boundaries (shell integration is off, or the pane belongs to a remote domain)",
                    pane_id
                );
            }
            let lines: Vec<_> = resp
                .lines
                .extract_data()
                .0
                .into_iter()
                .map(|(_idx, line)| line)
                .collect();
            let output = if self.escapes {
                lines_to_escapes(lines)?
            } else {
                lines
                    .iter()
                    .map(|line| line.as_str().into_owned())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if self.json {
                let payload = LastCommandJson {
                    output,
                    exit_code: resp.exit_status,
                };
                println!("{}", serde_json::to_string(&payload)?);
            } else if !output.is_empty() {
                println!("{}", output);
            }
            return Ok(());
        }

        let info = client
            .get_dimensions(codec::GetPaneRenderableDimensions { pane_id })
            .await?;

        let start_line = match self.start_line {
            None => info.dimensions.physical_top,
            Some(n) if n >= 0 => info.dimensions.physical_top + n as StableRowIndex,
            Some(n) => {
                let line = info.dimensions.physical_top + n as StableRowIndex;
                if line < info.dimensions.scrollback_top {
                    info.dimensions.scrollback_top
                } else {
                    line
                }
            }
        };

        let end_line = match self.end_line {
            None => info.dimensions.physical_top + info.dimensions.viewport_rows as StableRowIndex,
            Some(n) if n >= 0 => info.dimensions.physical_top + n as StableRowIndex,
            Some(n) => {
                let line = info.dimensions.physical_top + n as StableRowIndex;
                if line < info.dimensions.scrollback_top {
                    info.dimensions.scrollback_top
                } else {
                    line
                }
            }
        };

        let lines = client
            .get_lines(codec::GetLines {
                pane_id: pane_id.into(),
                lines: vec![start_line..end_line + 1],
            })
            .await?;

        let lines = lines
            .lines
            .extract_data()
            .0
            .into_iter()
            .map(|(_idx, line)| line)
            .collect();

        if self.escapes {
            println!("{}", lines_to_escapes(lines)?);
        } else {
            lines.iter().for_each(|line| println!("{}", line.as_str()));
        }
        Ok(())
    }
}
