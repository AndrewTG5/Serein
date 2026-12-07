//! Connection recovery banner and client diagnostic summary.
use crate::{MessagingUi, design, icons};

impl MessagingUi {
	/// Gateway-recovery notice stacked into the account card, tinted with the warning colour.
	/// The whole row requests an immediate reconnect.
	/// `connecting`: the saved navigation is shown while the first connection is still being
	/// made, which a reconnect request cannot speed up, so the row is a plain status.
	pub(super) fn reconnecting_banner(&mut self, ui: &mut egui::Ui, first: bool, connecting: bool) {
		let colors = design::palette(ui);
		let label = if connecting {
			format!(
				"{}…",
				crate::i18n::translate("main-restoring-connecting-to-discord")
			)
		} else {
			crate::i18n::translate("reconnecting")
		};
		let action = crate::i18n::translate("reconnect-now");
		let tint = if connecting {
			colors.muted
		} else {
			colors.warning
		};
		let (rect, response) = ui.allocate_exact_size(
			egui::vec2(ui.available_width(), 32.0),
			if connecting {
				egui::Sense::hover()
			} else {
				egui::Sense::click()
			},
		);
		let hovered = !connecting && (response.hovered() || response.has_focus());
		let top = if first { 8 } else { 0 };
		ui.painter().rect_filled(
			rect,
			egui::CornerRadius {
				nw: top,
				ne: top,
				sw: 0,
				se: 0,
			},
			tint.gamma_multiply(if hovered { 0.18 } else { 0.12 }),
		);
		let mut content = ui.new_child(
			egui::UiBuilder::new()
				.max_rect(rect.shrink2(egui::vec2(10.0, 0.0)))
				.layout(egui::Layout::left_to_right(egui::Align::Center)),
		);
		let ui = &mut content;
		ui.spacing_mut().item_spacing.x = 8.0;
		let (mark, _) = ui.allocate_exact_size(egui::vec2(15.0, 15.0), egui::Sense::hover());
		icons::paint(ui.painter(), icons::Icon::Reload, mark, tint);
		ui.add(
			egui::Label::new(design::medium(ui, &label, 12.0).color(tint))
				.truncate()
				.selectable(false),
		);
		if connecting {
			response.widget_info(|| {
				egui::WidgetInfo::labeled(egui::Role::Label, ui.is_enabled(), &label)
			});
			return;
		}
		ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
			let color = if hovered {
				colors.warning
			} else {
				colors.warning.gamma_multiply(0.75)
			};
			ui.add(
				egui::Label::new(design::medium(ui, &action, 11.0).color(color))
					.truncate()
					.selectable(false),
			);
		});
		response.widget_info(|| {
			egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &action)
		});
		if response.clicked() {
			self.reconnect_requested = true;
		}
	}

	/// Formats system and client environment details for issue reports.
	pub fn diagnostic_info(&self, ctx: &egui::Context) -> String {
		let os = std::env::consts::OS;
		let arch = std::env::consts::ARCH;
		let channel = match self.build.channel {
			design::Channel::Stable => "Stable",
			design::Channel::Nightly => "Nightly",
			design::Channel::Dev => "Dev",
		};
		let theme_mode = match ctx.theme() {
			egui::Theme::Dark => "Dark",
			egui::Theme::Light => "Light",
		};
		let theme_variant = design::variant().label();
		let scale = ctx.pixels_per_point();

		#[cfg(target_os = "linux")]
		let session_type = std::env::var("XDG_SESSION_TYPE")
			.map(|s| format!(" ({s})"))
			.unwrap_or_default();
		#[cfg(not(target_os = "linux"))]
		let session_type = "";

		// The adapter is what graphics reports hinge on.
		let graphics = if self.gpu_adapter.is_empty() {
			String::new()
		} else {
			format!("\n- **Graphics:** {}", self.gpu_adapter)
		};

		format!(
			"- **Serein Version:** {} ({channel})\n- **Operating System:** {os} ({arch}){session_type}{graphics}\n- **Display Scale:** {scale:.2}\n- **Theme:** {theme_mode} ({theme_variant})",
			self.build.version,
		)
	}

	/// Copies formatted diagnostics to clipboard and sets a temporary feedback countdown.
	pub fn copy_diagnostic_info(&mut self, ctx: &egui::Context) {
		let info = self.diagnostic_info(ctx);
		ctx.copy_text(info);
		self.copied_diagnostics = Some(ctx.input(|i| i.time) + 2.5);
		ctx.request_repaint_after(std::time::Duration::from_secs(3));
	}
}
