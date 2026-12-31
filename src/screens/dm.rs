//! Direct-message conversation shown in the main area of the home screen.

use iced::widget::image::Handle as ImageHandle;
use chrono::{DateTime, Datelike, Local, NaiveDate};
use iced::widget::{Space, button, column, container, row, scrollable, stack, text, text_input};
use iced::{Element, Length, alignment};
use lumora_proto::{DirectMessage, FriendInfo, PeerInfo};

use crate::components::social::avatar_status;
use crate::icons::{Icon, icon};
use crate::screens::friends::{DM_INPUT, DM_SCROLL, Message, fit_chars};
use crate::screens::room::ellipsize;
use crate::{chat, components, theme};

/// Consecutive messages of one side within this window share a header.
const GROUP_WINDOW_MS: u64 = 5 * 60 * 1000;

/// One run of messages by the same side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmGroup {
    pub outgoing: bool,
    pub timestamp_ms: u64,
    /// (text, delivered); `delivered` is only meaningful for outgoing messages.
    pub lines: Vec<(String, bool)>,
}

pub fn group_dms(messages: &[DirectMessage]) -> Vec<DmGroup> {
    let mut groups: Vec<DmGroup> = Vec::new();
    for m in messages {
        if let Some(g) = groups.last_mut()
            && g.outgoing == m.outgoing
            && local_date(g.timestamp_ms) == local_date(m.timestamp_ms)
            && m.timestamp_ms.saturating_sub(g.timestamp_ms) <= GROUP_WINDOW_MS
        {
            g.lines.push((m.text.clone(), m.delivered));
            continue;
        }
        groups.push(DmGroup {
            outgoing: m.outgoing,
            timestamp_ms: m.timestamp_ms,
            lines: vec![(m.text.clone(), m.delivered)],
        });
    }
    groups
}

/// Readable width of the conversation column.
const COLUMN_W: f32 = 720.0;
const AVATAR: f32 = 36.0;

const MONTHS: [&str; 12] =
    ["Ocak", "Şubat", "Mart", "Nisan", "Mayıs", "Haziran", "Temmuz", "Ağustos", "Eylül", "Ekim", "Kasım", "Aralık"];

fn local_date(timestamp_ms: u64) -> Option<NaiveDate> {
    DateTime::from_timestamp_millis(timestamp_ms as i64).map(|t| t.with_timezone(&Local).date_naive())
}

/// Text of the separator above the first message of a day.
pub fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    if day == today {
        return "Bugün".into();
    }
    if today.pred_opt() == Some(day) {
        return "Dün".into();
    }
    let month = MONTHS[day.month0() as usize];
    if day.year() == today.year() {
        format!("{} {month}", day.day())
    } else {
        format!("{} {month} {}", day.day(), day.year())
    }
}

fn day_separator<'a>(label: String) -> Element<'a, Message> {
    let line = || container(components::divider()).width(Length::Fill);
    row![line(), text(label).size(theme::SMALL).font(theme::FONT_MEDIUM).style(theme::faint), line()]
        .spacing(theme::SPACE_3)
        .align_y(alignment::Vertical::Center)
        .into()
}

fn group_view<'a>(g: DmGroup, who: &PeerInfo, photo: Option<&ImageHandle>) -> Element<'a, Message> {
    let mut body = column![
        row![
            text(who.name.clone()).size(theme::BODY).font(theme::FONT_SEMIBOLD),
            text(chat::format_time(g.timestamp_ms)).size(theme::SMALL).style(theme::faint),
        ]
        .spacing(theme::SPACE_2)
        .align_y(alignment::Vertical::Center)
    ]
    .spacing(theme::SPACE_1)
    .width(Length::Fill);
    for (t, delivered) in g.lines {
        // Long words / links wrap inside the column instead of running out of it.
        let line = text(t).size(theme::BODY).wrapping(text::Wrapping::WordOrGlyph).width(Length::Fill);
        body = body.push(if g.outgoing && !delivered {
            column![line.style(theme::muted), text("Gönderiliyor…").size(theme::CAPTION).style(theme::faint)].spacing(1)
        } else {
            column![line]
        });
    }
    row![components::avatar_or_photo(who, AVATAR, photo), body].spacing(theme::SPACE_3).into()
}

/// Centers `content` in the readable column.
fn column_of<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(container(content).max_width(COLUMN_W)).center_x(Length::Fill).into()
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a>(
    friend: &'a FriendInfo,
    messages: &'a [DirectMessage],
    me: &PeerInfo,
    input: &'a str,
    call_active: bool,
    photo: Option<&'a ImageHandle>,
    my_photo: Option<&'a ImageHandle>,
    width: f32,
) -> Element<'a, Message> {
    let peer = PeerInfo { id: friend.id.clone(), name: friend.display_name().to_string() };
    let status = if friend.in_room {
        text("Bir odada").style(theme::in_room_text)
    } else if friend.online {
        text("Çevrimiçi").style(theme::success)
    } else {
        text("Çevrimdışı").style(theme::muted)
    };
    // Offline friends keep a disabled button that says why.
    let can_call = friend.online && !call_active;
    let color = if can_call { iced::Color::WHITE } else { theme::with_alpha(iced::Color::WHITE, 0.45) };
    let call = button(
        row![icon(Icon::Phone, 16.0, color), text("Ara").size(theme::BODY).font(theme::FONT_MEDIUM)]
            .spacing(theme::SPACE_2)
            .height(Length::Fill)
            .align_y(alignment::Vertical::Center),
    )
    .height(theme::CONTROL_H)
    .padding([0, 14])
    .on_press_maybe(can_call.then(|| Message::Call(friend.id.clone())))
    .style(theme::primary_button);
    let call: Element<'a, Message> = if can_call {
        call.into()
    } else {
        let why = if friend.online { "Zaten bir arama var" } else { "Çevrimdışı" };
        components::with_tooltip(call, why, iced::widget::tooltip::Position::Bottom)
    };
    let name_max = fit_chars(width - 32.0 - 28.0 - 80.0 - 90.0 - 40.0, 9.6);
    let header = components::header_bar(
        row![
            avatar_status(&peer, 28.0, Some(friend.online), theme::BG_0, photo),
            text(ellipsize(friend.display_name(), name_max))
                .size(theme::TITLE)
                .font(theme::FONT_SEMIBOLD)
                .wrapping(text::Wrapping::None),
            status.size(theme::SMALL).wrapping(text::Wrapping::None),
            Space::new().width(Length::Fill),
            call,
        ]
        .spacing(10)
        .align_y(alignment::Vertical::Center),
    );

    let history: Element<'a, Message> = if messages.is_empty() {
        components::empty_state(
            Icon::MessageSquare,
            "Henüz mesaj yok",
            format!("{} ile yazışmanın başlangıcı. İlk mesajı sen gönder.", ellipsize(friend.display_name(), 32)),
            None,
        )
    } else {
        let today = Local::now().date_naive();
        let mut list = column![].spacing(theme::SPACE_4).padding([theme::SPACE_4, theme::SPACE_6]);
        let mut day = None;
        for g in group_dms(messages) {
            let date = local_date(g.timestamp_ms);
            if date != day {
                day = date;
                if let Some(d) = date {
                    list = list.push(day_separator(day_label(d, today)));
                }
            }
            let (who, pic) = if g.outgoing { (me, my_photo) } else { (&peer, photo) };
            list = list.push(group_view(g, who, pic));
        }
        // Short conversations sit just above the composer.
        container(
            scrollable(column_of(list)).id(DM_SCROLL).direction(theme::scrollbar()).style(theme::scroll).width(Length::Fill),
        )
        .height(Length::Fill)
        .align_y(alignment::Vertical::Bottom)
        .into()
    };

    let placeholder = format!("{} kişisine mesaj yaz", ellipsize(friend.display_name(), fit_chars(width - 260.0, 8.0)));
    let field = text_input(&placeholder, input)
        .id(DM_INPUT)
        .on_input(Message::DmInput)
        .on_submit(Message::DmSend)
        .padding(iced::Padding { top: 12.0, right: 52.0, bottom: 12.0, left: 14.0 })
        .size(theme::BODY)
        .style(theme::input)
        .width(Length::Fill);
    let can_send = !input.trim().is_empty();
    let send = button(
        container(icon(Icon::Send, 16.0, if can_send { iced::Color::WHITE } else { theme::TEXT_FAINT })).center(Length::Fill),
    )
    .width(theme::CONTROL_H)
    .height(theme::CONTROL_H)
    .padding(0)
    .on_press_maybe(can_send.then_some(Message::DmSend))
    .style(if can_send { theme::primary_button } else { theme::ghost_button });
    let composer = stack![
        field,
        container(components::with_tooltip(send, "Gönder", iced::widget::tooltip::Position::Top))
            .padding([0, 6])
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Right)
            .align_y(alignment::Vertical::Center)
    ];

    column![
        header,
        container(history).height(Length::Fill),
        column_of(container(composer).padding(iced::Padding {
            top: theme::SPACE_2,
            right: theme::SPACE_6,
            bottom: theme::SPACE_4,
            left: theme::SPACE_6,
        })),
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumora_proto::PeerId;

    fn dm(outgoing: bool, text: &str, ts: u64, delivered: bool) -> DirectMessage {
        DirectMessage { with: PeerId("a".into()), outgoing, text: text.into(), timestamp_ms: ts, delivered }
    }

    #[test]
    fn groups_by_side_and_window() {
        let g = group_dms(&[
            dm(false, "1", 0, true),
            dm(false, "2", 1000, true),
            dm(true, "3", 2000, false),
            dm(true, "4", GROUP_WINDOW_MS + 5000, true),
        ]);
        assert_eq!(g.len(), 3);
        assert_eq!(g[0].lines.len(), 2);
        assert_eq!(g[1].lines, vec![("3".to_string(), false)]);
    }

    #[test]
    fn day_labels() {
        let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap();
        let today = d(2026, 1, 1);
        assert_eq!(day_label(today, today), "Bugün");
        assert_eq!(day_label(d(2025, 12, 31), today), "Dün");
        assert_eq!(day_label(d(2025, 3, 5), today), "5 Mart 2025");
        assert_eq!(day_label(d(2026, 2, 9), d(2026, 8, 1)), "9 Şubat");
    }
}
