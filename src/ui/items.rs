//! The item tab: everything held as tiles, then tables by kind: the skill materials, the
//! ooparts, and the currencies (the user's of 2026-10-21).

use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};

use super::{
    Aoi, icons,
    parts::{self, RowSize, Tile, raise_cell, tier_row},
    theme::{FS_CAPTION, FS_SM, SP_1, SP_2, SP_3, SP_4, Theme},
    widgets::{text, tooltip},
};
use crate::view;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sub {
    All,
    Skills,
    Ooparts,
    Currency,
}

impl Sub {
    pub const ALL: [(Self, &'static str); 4] = [
        (Self::All, "全体"),
        (Self::Skills, "スキル素材"),
        (Self::Ooparts, "オーパーツ"),
        (Self::Currency, "通貨等"),
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Skills => "skills",
            Self::Ooparts => "ooparts",
            Self::Currency => "currency",
        }
    }
}

/// What the item tab tells before anything of its list is read.
pub const EMPTY: &str = "ブルーアーカイブのアイテム一覧を「デフォルト」の昇順で開いてスクロールすると、見えたアイテムの個数がここに並びます。";

impl Aoi {
    pub(super) fn items_tab(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.shown.items.is_empty() {
            return super::widgets::empty(theme, "items", EMPTY).into_any_element();
        }
        let sub = self.items_sub;
        let subtabs = super::subtabs(
            theme,
            "items",
            &Sub::ALL,
            sub,
            cx.listener(|this, sub: &Sub, _, cx| {
                this.items_sub = *sub;
                cx.notify();
            }),
        );
        let body = match sub {
            Sub::All => self.held_tiles(theme, window, cx),
            Sub::Skills => self.skills(theme).into_any_element(),
            Sub::Ooparts => self.ooparts(theme).into_any_element(),
            Sub::Currency => self.currency(theme, window).into_any_element(),
        };
        // Every item a list of its own, scrolling by itself; the tables in the frame's scroll.
        let body = if sub == Sub::All {
            body
        } else {
            super::scroll("items-scroll", &self.content)
                .child(body)
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(subtabs)
            .child(body)
            .into_any_element()
    }

    /// Every item or piece of equipment held, by its icon, the count at its corner and the
    /// name on hover, narrowed by the search.
    pub(super) fn held_tiles(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let items = self.tab == super::Tab::Items;
        let query = self.query.read(cx).text().to_owned();
        let rows = if items {
            &self.shown.items
        } else {
            &self.shown.equipment
        };
        let shown = view::filter_rows(rows, &query);
        let search = super::search(theme, &self.query, window, cx);
        if shown.is_empty() {
            return div()
                .flex()
                .flex_col()
                .child(search)
                .child(super::widgets::empty(
                    theme,
                    "no-match",
                    "一致する項目がありません",
                ))
                .into_any_element();
        }
        let tiles = shown
            .iter()
            .map(|row| Tile {
                key: row.id.to_string(),
                icon: row.icon.clone(),
                title: view::tile_title(row.id, &row.name, row.eleph, &self.shown.students),
                badge: row.tier.map(|t| format!("T{t}")),
                count: Some(view::format_count(row.count)),
                face: items
                    .then(|| super::face_color(theme, view::good_face(row.eleph, row.rarity)))
                    .flatten(),
                sold: false,
            })
            .collect();
        let id = if items {
            "item-tiles"
        } else {
            "equipment-tiles"
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(search)
            .child(
                parts::tiles_list(id, parts::content_width(window), tiles)
                    .flex_1()
                    .min_h_0(),
            )
            .into_any_element()
    }

    /// The bounties' table of counts (the user's 2026-11-09 「アイテムのスキル素材も同じ形にしてく
    /// ださい」): the secret notes, the choice boxes summed, then each school on a row, its BDs'
    /// and tech notes' counts either side of the slash, the three great schools first. Every row
    /// half again as tall as the bounties' (see `RowSize::HALF_AGAIN`).
    fn skills(&self, theme: &Theme) -> impl IntoElement + use<> {
        let kinds = &self.shown.kinds;
        let size = RowSize::HALF_AGAIN;
        let mut rows = Vec::new();
        if let Some(note) = kinds.secret.first() {
            // The note and its fragments split as a school's BD and note, in the top tier's
            // column, whose colour they had: bare counts tell them apart only so.
            let secret: Vec<_> = kinds.secret.iter().map(Some).collect();
            rows.push(parts::counts_row(
                parts::named(
                    "skills-secret".to_owned(),
                    &note.name,
                    parts::item_picture(&note.icon, size),
                ),
                (0..4).map(|t| match t {
                    3 => parts::counts_cell(theme, "skills-secret-3".to_owned(), t, &secret, &[]),
                    _ => parts::blank_cell().into_any_element(),
                }),
                size,
            ));
        }
        if let Some(boxes) = view::box_totals(&kinds.skill_boxes) {
            rows.push(parts::counts_row(
                boxes_label("skills-boxes", "選択ボックスの合計"),
                (0..4).map(|t| {
                    let (bd, notes) = (boxes.bd[t].as_ref(), boxes.notes[t].as_ref());
                    parts::counts_cell(
                        theme,
                        format!("skills-boxes-{t}"),
                        t,
                        &[bd.map(|b| &b.cell), notes.map(|b| &b.cell)],
                        &[
                            bd.map(|b| b.parts.as_str()),
                            notes.map(|b| b.parts.as_str()),
                        ],
                    )
                }),
                size,
            ));
        }
        rows.extend(
            kinds
                .schools
                .iter()
                .map(|school| parts::school_row(theme, "skills", school, 0..4, size)),
        );
        div().flex().flex_col().gap(px(2.)).children(rows)
    }

    /// The bounties' oopart rows (the user's 2026-11-09 「オーパーツのタブも同じ形にしてください」):
    /// their choice boxes on the top row, apart from the ooparts under them (the user's of
    /// 2026-10-29), then an oopart a row, its top tier's picture at the left, the counts alone.
    fn ooparts(&self, theme: &Theme) -> impl IntoElement + use<> {
        let kinds = &self.shown.kinds;
        let boxes = kinds.oopart_boxes.iter().any(Option::is_some);
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .when(boxes, |t| {
                t.child(
                    parts::counts_row(
                        boxes_label("ooparts-boxes", "選択ボックス"),
                        parts::tier_counts(theme, "ooparts-boxes", &kinds.oopart_boxes),
                        RowSize::LOW,
                    )
                    .mb(SP_2),
                )
            })
            .children(
                kinds.ooparts.iter().enumerate().map(|(k, tiers)| {
                    parts::oopart_row(theme, &format!("ooparts-oopart{k}"), tiers)
                }),
            )
    }

    /// The credits and the reports in students raised, as the commissions count them, then the
    /// coins held (the user's of 2026-10-29: 「通貨等」).
    fn currency(&self, theme: &Theme, window: &Window) -> impl IntoElement + use<> {
        let rows = view::currency_rows(&self.shown.work.commissions);
        let coins = view::currency_coins(&self.shown.kinds.coins, &self.shown.shops);
        let tiles = coins
            .iter()
            .map(|coin| Tile {
                key: format!("coin-{}", coin.name),
                icon: coin.icon.clone(),
                title: coin.name.clone(),
                badge: None,
                count: Some(view::held_text(coin.held)),
                face: None,
                sold: false,
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .child(raise_rows(theme, "commissions", &rows, false))
            .child(
                div()
                    .mt(SP_4)
                    .mb(SP_2)
                    .text_size(FS_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted)
                    .child(text("コイン")),
            )
            .child(parts::tiles(
                theme,
                parts::content_width(window),
                tiles,
                |_| None,
            ))
    }
}

/// Rows of students raised (the work tab's and the item tab's 通貨等, drawn as the enhancement
/// materials' rows): a title over the tiers or the credits held, the students it raises at the
/// right; the one raising more green, fewer orange (red where `fewer_red`), the school to play
/// first red.
pub fn raise_rows(
    theme: &Theme,
    kind: &str,
    rows: &[view::RaiseRow],
    fewer_red: bool,
) -> impl IntoElement + use<> {
    div()
        .flex()
        .flex_col()
        .children(rows.iter().enumerate().map(|(i, row)| {
            let color = match row.tone {
                Some(view::Tone::More) => Some(theme.ok),
                Some(view::Tone::Fewer) if fewer_red => Some(theme.danger),
                Some(view::Tone::Fewer) => Some(theme.warn),
                Some(view::Tone::First) => Some(theme.danger),
                _ => None,
            };
            let title_color = if row.tone == Some(view::Tone::First) {
                theme.danger
            } else {
                theme.muted
            };
            let held = match &row.held {
                view::RaiseHeld::Tiers(tiers) => {
                    tier_row(theme, &format!("{kind}-{}", row.key), tiers)
                        .flex_1()
                        .into_any_element()
                }
                view::RaiseHeld::Credits(credits) => div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(SP_2)
                    .py(SP_1)
                    .px(px(10.))
                    .bg(theme.tiers[0])
                    .child(icons::icon("currency_icon_gold", px(40.)).w(px(50.)))
                    .child(text(credits.clone()))
                    .into_any_element(),
            };
            div()
                .id(SharedString::from(format!("{kind}-{}", row.key)))
                .role(Role::Row)
                .aria_label(row.title.clone())
                .when_some(row.why.clone().filter(|w| !w.is_empty()), |r, why| {
                    r.tooltip(tooltip(why))
                })
                .flex()
                .flex_col()
                .child(
                    div()
                        .pt(if i == 0 { SP_1 } else { SP_3 })
                        .pb(SP_1)
                        .text_size(FS_SM)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(title_color)
                        .child(text(row.title.clone())),
                )
                .child(div().flex().items_center().child(held).child(raise_cell(
                    theme,
                    &row.students,
                    &row.numerator,
                    &row.denominator,
                    color,
                )))
        }))
}

/// The choice boxes' row's caption at its left, what it sums on hover.
fn boxes_label(id: &str, name: &str) -> AnyElement {
    let label = div()
        .text_size(FS_CAPTION)
        .whitespace_nowrap()
        .child(text("選択"));
    parts::named(id.to_owned(), name, label)
}
