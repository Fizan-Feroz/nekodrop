// SPDX-License-Identifier: GPL-2.0-only
use super::*;
use std::sync::OnceLock;

pub fn installed() -> bool {
    static PRESENT: OnceLock<bool> = OnceLock::new();
    *PRESENT.get_or_init(|| nekodrop_mcp::plugin().is_ok_and(|p| p.is_file()))
}

impl Ui {
    pub(super) fn mcp_page(&self, cx: &mut Context<Self>) -> Div {
        let status = &self.state.mcp;
        let mut top = 16.;
        let mut root = div().relative().w_full();
        let mut access = forms::Group::new();
        for (i, key, on) in [
            (0, "mcp.enable", status.enabled),
            (1, "mcp.write", status.write),
        ] {
            let y = access.row(cx, L::t(key), L::t(&format!("{key}.hint")), 38., false);
            let toggle = pages::toggle(482., y - 10., on, self.still);
            if i == 1 && !status.enabled {
                access.child(toggle.opacity(0.4));
            } else {
                access.child(click(toggle, 91200 + i, cx, move |s, _, cx| {
                    let a = &mut s.state.mcp;
                    let (enabled, write) = if i == 0 {
                        (!a.enabled, false)
                    } else {
                        (a.enabled, !a.write)
                    };
                    if s.demo {
                        a.enabled = enabled;
                        a.write = write
                    } else {
                        s.dispatch(live::Action::Mcp(enabled, write));
                    }
                    cx.notify();
                }));
            }
        }
        if status.write {
            let mid = access.row(cx, L::t("mcp.trial"), L::t("mcp.trial.hint"), 38., false);
            access.child(click(
                pages::toggle(482., mid - 10., status.tune, self.still),
                91204,
                cx,
                |s, _, cx| {
                    let on = !s.state.mcp.tune;
                    if s.demo {
                        s.state.mcp.tune = on
                    } else {
                        s.dispatch(live::Action::McpTune(on))
                    }
                    cx.notify();
                },
            ));
        }
        root = access.place(root, &mut top);
        let mut setup = forms::Group::new().title(L::t("mcp.setup"));
        for (i, key) in ["mcp.prompt", "mcp.config"].into_iter().enumerate() {
            let y = setup.row(cx, L::t(key), L::t(&format!("{key}.hint")), 84., false);
            setup.child(click(button(436.,y-15.,84.,30.,L::t("mcp.copy"),false),91202+i,cx,move|s,_,cx|{
                if let Ok(path)=nekodrop_mcp::plugin(){
                    let config=serde_json::json!({"mcpServers":{"nekodrop":{"command":path,"args":["--stdio"]}}});
                    let text=if i==0{L::f("mcp.setupPrompt",&[&config])}else{serde_json::to_string_pretty(&config).unwrap_or_default()};
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    s.prefs.message=L::t("plugin.copied");
                }
            }));
        }
        root = setup.place(root, &mut top);
        let mut activity = forms::Group::new();
        let text = L::t(if status.failed {
            "mcp.failed"
        } else if !status.enabled {
            "mcp.off"
        } else if status.write {
            "mcp.writable"
        } else {
            "mcp.read"
        });
        let y = activity.row(cx, L::t("mcp.status"), String::new(), 220., false);
        activity.child(
            at(280., y - 14., 240., 28.)
                .flex()
                .items_center()
                .justify_end()
                .child(label(text, 13., if status.enabled { TEAL } else { SUB })),
        );
        if status.enabled {
            let y = activity.row(cx, L::t("mcp.activity"), String::new(), 128., false);
            activity.child(
                at(384., y - 14., 136., 28.)
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(label(
                        format!("{} / {}", status.calls, status.changes),
                        13.,
                        SUB,
                    )),
            );
        }
        root = activity.place(root, &mut top);
        let mut tests = forms::Group::new().title(L::t("mcp.test"));
        for (i, key) in ["mcp.peer", "mcp.phone"].into_iter().enumerate() {
            let mid = tests.row(cx, L::t(key), L::t(&format!("{key}.hint")), 84., false);
            tests.child(click(
                button(436., mid - 15., 84., 30., L::t("mcp.copy"), false),
                91205 + i,
                cx,
                move |s, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(L::t(&format!(
                        "{key}.prompt"
                    ))));
                    s.prefs.message = L::t("plugin.copied");
                },
            ));
        }
        root = tests.place(root, &mut top);
        root.h(px(top + 4.))
    }
}
