use super::*;
use aeris_desktop::command_registry;
use aeris_localization::{panels, tr};

const COMMAND_PALETTE_LIMIT: usize = 8;

impl TerminalApp {
    pub(super) fn rendered_command_palette(
        &self,
        terminal: &Entity<Self>,
        cx: &App,
    ) -> Option<AnyElement> {
        let selected = self.overlays.command_palette_selection()?;
        let input = self.overlays.command_palette_input();
        let message = self.overlays.command_palette_message().map(str::to_string);
        let theme = &self.theme;
        let colors = theme.colors;
        let query = input.read(cx).value().to_string();
        let results = command_registry::search(&query, COMMAND_PALETTE_LIMIT);
        let mnemonic = command_registry::parse_mnemonic(&query);
        let dismiss = terminal.clone();
        let rows = results.into_iter().enumerate().map(|(index, spec)| {
            command_row(
                terminal,
                spec,
                &self.chrome.preferences().shortcut_overrides,
                index,
                index == selected,
                theme,
            )
        });
        let mnemonic_row = mnemonic
            .as_ref()
            .map(|mnemonic| mnemonic_command_row(terminal, mnemonic, theme));
        Some(
            Dialog::new(
                "command_palette",
                DialogSize::Lg,
                theme,
                move |window, cx| {
                    dismiss.update(cx, |terminal, terminal_cx| {
                        terminal.close_command_palette(window, terminal_cx);
                    });
                },
            )
            .align(DialogAlign::Top)
            .list_body()
            .max_height(px(520.0))
            .header(Input::new(input).platform(theme).flex_1())
            .children(mnemonic_row)
            .children(rows)
            .children(message.map(|message| {
                div()
                    .px_2()
                    .py_2()
                    .text_sm()
                    .text_color(gpui_color(colors.text_warning))
                    .child(message)
            }))
            .footer_leading(tr!(panels::PALETTE_FOOTER))
            .into_any_element(),
        )
    }
}

fn mnemonic_command_row(
    terminal: &Entity<TerminalApp>,
    mnemonic: &command_registry::Mnemonic,
    theme: &AerisTheme,
) -> AnyElement {
    let detail = format!(
        "{}{}{}",
        mnemonic.symbol.as_deref().unwrap_or_default(),
        mnemonic
            .chart
            .map_or_default(|id| format!(" · {}", command_registry::command(id).short_title.get())),
        mnemonic
            .interval
            .map_or_default(|id| format!(" · {}", command_registry::command(id).short_title.get()))
    );
    let label = tr!(panels::PALETTE_RUN, command = detail);
    let execute = terminal.clone();
    // The typed mnemonic is the palette's primary action, so it stays highlighted.
    MenuRow::search_result("command_palette_mnemonic", label, theme)
        .highlighted(true)
        .on_click(move |_, window, cx| {
            execute.update(cx, |terminal, terminal_cx| {
                terminal.execute_command_palette_query(window, terminal_cx);
            });
        })
        .into_any_element()
}

fn command_row(
    terminal: &Entity<TerminalApp>,
    spec: &'static command_registry::CommandSpec,
    overrides: &command_registry::ShortcutOverrides,
    index: usize,
    selected: bool,
    theme: &AerisTheme,
) -> AnyElement {
    let execute = terminal.clone();
    let shortcut = overrides
        .chords(spec.id)
        .first()
        .copied()
        .map(command_registry::ShortcutChord::label);
    MenuRow::search_result(("command_palette_row", index), spec.title.get(), theme)
        .highlighted(selected)
        .when_some(shortcut, MenuRow::detail)
        .on_click(move |_, window, cx| {
            execute.update(cx, |terminal, terminal_cx| {
                terminal.execute_registered_command(spec.id, window, terminal_cx);
                terminal.close_command_palette(window, terminal_cx);
            });
        })
        .into_any_element()
}
