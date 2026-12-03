use crate::quad::TripleLayerQuadAllocator;
use crate::termwindow::render::{forces_opaque_kaku_tui_window_background, RenderScreenLineParams};
use crate::utilsprites::RenderMetrics;
use config::ConfigHandle;
use mux::renderable::RenderableDimensions;
use wezterm_term::color::ColorAttribute;
use window::color::LinearRgba;

/// Layers for a retro tab drag, above the bar and stationary Touch Mode close
/// buttons (z 1), and below overlays and the agent title (z 30). Each tier
/// leaves the next z-index for that tab's Touch Mode close button.
pub(crate) const SLIDING_TAB_ZINDEX: i8 = 10;
pub(crate) const DRAGGED_TAB_ZINDEX: i8 = 12;

impl crate::TermWindow {
    /// Top edge of the tab bar row. Also valid while the bar is hidden, so
    /// the keyboard tab rename editor can open where the bar would sit.
    pub fn tab_bar_y(&self, tab_bar_height: f32) -> f32 {
        let border = self.get_os_border();
        if self.config.tab_bar_at_bottom {
            ((self.dimensions.pixel_height as f32) - tab_bar_height - border.bottom.get() as f32)
                .max(0.)
        } else {
            // Offset below the OS top inset so cells aren't clipped by the
            // macOS rounded corner / integrated buttons window mask.
            border.top.get() as f32
        }
    }

    pub fn paint_tab_bar(&mut self, layers: &mut TripleLayerQuadAllocator) -> anyhow::Result<()> {
        let tab_bar_height = self.tab_bar_pixel_height()?;
        let tab_bar_y = self.tab_bar_y(tab_bar_height);
        let panes = self.get_panes_to_render();
        let force_opaque_tab_bar_background = forces_opaque_kaku_tui_window_background(&panes);

        if self.config.use_fancy_tab_bar {
            if self.fancy_tab_bar.is_none() {
                let palette = self.palette().clone();
                let tab_bar = self.build_fancy_tab_bar(&palette)?;
                self.fancy_tab_bar.replace(tab_bar);
            }

            // In transparent mode, fill the tab bar area with a transparent
            // background so it blends consistently with the window.
            let window_is_transparent =
                !self.window_background.is_empty() || self.config.window_background_opacity != 1.0;
            if window_is_transparent && !force_opaque_tab_bar_background {
                let tab_bar_bg = if let Some(active) = self.get_active_pane_or_overlay() {
                    active
                        .palette()
                        .background
                        .to_linear()
                        .mul_alpha(self.config.window_background_opacity)
                } else {
                    self.palette()
                        .background
                        .to_linear()
                        .mul_alpha(self.config.window_background_opacity)
                };
                self.filled_rectangle(
                    layers,
                    0,
                    euclid::rect(
                        0.0,
                        tab_bar_y,
                        self.dimensions.pixel_width as f32,
                        tab_bar_height,
                    ),
                    tab_bar_bg,
                )?;
            }

            let mut fancy_ui_items = self.paint_fancy_tab_bar()?;
            self.ui_items.append(&mut fancy_ui_items);
            return Ok(());
        }

        let palette = self.palette().clone();

        // A tab drag draws the dragged tab, and the neighbors sliding out of
        // its way, at pixel offsets: the bar itself is a row of cells.
        self.cleanup_tab_animations();
        let tab_offsets = self.compute_tab_render_offsets();
        let dragged_idx = self
            .tab_drag_state
            .as_ref()
            .filter(|state| state.has_dragged)
            .map(|state| state.tab_idx);

        // A terminal row with line_height, top or bottom: titles sit centered
        // with room around them, and top tabs don't clip against the macOS
        // titlebar mask. The rename field sizes itself from this row (#382).
        let tab_metrics = self.render_metrics;
        let cell_width = tab_metrics.cell_size.width as f32;

        self.ui_items.append(&mut self.tab_bar.compute_ui_items(
            tab_bar_y as usize,
            tab_metrics.cell_size.height as usize,
            tab_metrics.cell_size.width as usize,
        ));

        let window_is_transparent =
            !self.window_background.is_empty() || self.config.window_background_opacity != 1.0;
        let effective_window_is_transparent =
            window_is_transparent && !force_opaque_tab_bar_background;
        let gl_state = self.render_state.as_ref().unwrap();
        let white_space = gl_state.util_sprites.white_space.texture_coords();
        let filled_box = gl_state.util_sprites.filled_box.texture_coords();
        let default_bg = palette
            .resolve_bg(ColorAttribute::Default)
            .to_linear()
            .mul_alpha(if effective_window_is_transparent {
                0.
            } else {
                self.config.text_background_opacity
            });
        let tab_bar_bg = if let Some(active) = self.get_active_pane_or_overlay() {
            active
                .palette()
                .background
                .to_linear()
                .mul_alpha(self.config.window_background_opacity)
        } else {
            palette
                .background
                .to_linear()
                .mul_alpha(self.config.window_background_opacity)
        };

        if effective_window_is_transparent {
            self.filled_rectangle(
                layers,
                0,
                euclid::rect(
                    0.0,
                    tab_bar_y,
                    self.dimensions.pixel_width as f32,
                    tab_bar_height,
                ),
                tab_bar_bg,
            )?;
        }

        let cursor = Default::default();
        let dims = |cols: usize| RenderableDimensions {
            cols,
            physical_top: 0,
            scrollback_rows: 0,
            scrollback_top: 0,
            viewport_rows: 1,
            dpi: self.terminal_size.dpi,
            pixel_height: tab_metrics.cell_size.height as usize,
            pixel_width: self.terminal_size.pixel_width,
            reverse_video: false,
        };
        let params = |line, left_pixel_x, pixel_width, dims| RenderScreenLineParams {
            top_pixel_y: tab_bar_y,
            left_pixel_x,
            pixel_width,
            stable_line_idx: None,
            line,
            selection: 0..0,
            cursor: &cursor,
            palette: &palette,
            dims,
            config: &self.config,
            cursor_border_color: LinearRgba::default(),
            foreground: palette.foreground.to_linear(),
            pane: None,
            is_active: true,
            selection_fg: LinearRgba::default(),
            selection_bg: LinearRgba::default(),
            cursor_fg: LinearRgba::default(),
            cursor_bg: LinearRgba::default(),
            cursor_is_default_color: true,
            white_space,
            filled_box,
            window_is_transparent: effective_window_is_transparent,
            default_bg,
            style: None,
            font: None,
            use_pixel_positioning: self.config.experimental_pixel_positioning,
            render_metrics: tab_metrics,
            shape_key: None,
            password_input: false,
        };

        let (base_line, mut lifted) = if tab_offsets.is_empty() {
            (None, vec![])
        } else {
            let (base, lifted) = self
                .tab_bar
                .lift_tabs(|tab_idx| tab_offsets.contains_key(&tab_idx));
            (Some(base), lifted)
        };
        let bar_dims = dims(self.dimensions.pixel_width / tab_metrics.cell_size.width as usize);
        self.render_screen_line(
            params(
                base_line.as_ref().unwrap_or_else(|| self.tab_bar.line()),
                0.,
                self.dimensions.pixel_width as f32,
                &bar_dims,
            ),
            layers,
        )?;

        // Neighbors slide above the bar, and the dragged tab is drawn last on
        // its own layer, so it covers whatever it passes over.
        lifted.sort_by_key(|(tab_idx, _, _)| Some(*tab_idx) == dragged_idx);
        let lifted_dims: Vec<_> = lifted.iter().map(|(_, _, line)| dims(line.len())).collect();
        for ((tab_idx, first_cell, line), tab_dims) in lifted.iter().zip(lifted_dims.iter()) {
            let zindex = if Some(*tab_idx) == dragged_idx {
                DRAGGED_TAB_ZINDEX
            } else {
                SLIDING_TAB_ZINDEX
            };
            let layer = gl_state.layer_for_zindex(zindex)?;
            let mut lifted_layers = layer.quad_allocator();
            let left = *first_cell as f32 * cell_width + tab_offsets[tab_idx];
            let width = line.len() as f32 * cell_width;
            if effective_window_is_transparent {
                // Tab cells sit on the window background here, so give the
                // lifted tab the bar's own fill to hide what it passes over.
                self.filled_rectangle(
                    &mut lifted_layers,
                    0,
                    euclid::rect(left, tab_bar_y, width, tab_bar_height),
                    tab_bar_bg,
                )?;
            }
            self.render_screen_line(params(line, left, width, tab_dims), &mut lifted_layers)?;
        }

        if self.touch_mode {
            self.paint_tab_close_buttons(
                tab_bar_y,
                tab_metrics.cell_size.height as f32,
                &tab_offsets,
                dragged_idx,
            )?;
        }
        Ok(())
    }

    pub fn tab_bar_pixel_height_impl(
        config: &ConfigHandle,
        fontconfig: &wezterm_font::FontConfiguration,
        render_metrics: &RenderMetrics,
    ) -> anyhow::Result<f32> {
        if config.use_fancy_tab_bar {
            let font = fontconfig.title_font()?;
            Ok((font.metrics().cell_height.get() as f32 * 1.75).ceil())
        } else {
            // One terminal row, line_height included, at the top or bottom:
            // the compact natural height read as cramped at the bottom.
            Ok(render_metrics.cell_size.height as f32)
        }
    }

    /// Cheap approximation of tab bar height that avoids the ~485ms cost of
    /// resolving the title font on macOS cold start (CoreText substitution
    /// lookup + HarfBuzz shaper init). Used only to compute initial window
    /// dimensions; the real height is computed lazily on first render via
    /// `tab_bar_pixel_height()`.
    pub fn estimated_tab_bar_pixel_height(
        config: &ConfigHandle,
        render_metrics: &RenderMetrics,
    ) -> f32 {
        if config.use_fancy_tab_bar {
            // Mirror tab_bar_pixel_height_impl's fancy-path formula, but use
            // the terminal cell height as a stand-in for the title font cell
            // height. The two differ by ~1-2 pixels in typical configs.
            (render_metrics.cell_size.height as f32 * 1.75).ceil()
        } else {
            render_metrics.cell_size.height as f32
        }
    }

    pub fn tab_bar_pixel_height(&self) -> anyhow::Result<f32> {
        Self::tab_bar_pixel_height_impl(&self.config, &self.fonts, &self.render_metrics)
    }
}
