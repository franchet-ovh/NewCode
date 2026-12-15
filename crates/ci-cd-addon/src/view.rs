use crate::{App, Detail, Item};
use focus_addon_sdk::{
    Badge, ButtonRole as B, ButtonStyle, RowLayout as L, TextRole, View, Widget as W,
};
use std::time::Duration;

fn countdown(remaining: Duration) -> String {
    let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn issue_badges(issue: &Item) -> Vec<Badge> {
    issue
        .labels
        .iter()
        .flatten()
        .map(|label| Badge {
            text: label.name.clone(),
            color: label.color,
        })
        .collect()
}

impl App {
    pub(crate) fn form_key(&self) -> String {
        let repo = self.repo().map(|r| r.slug()).unwrap_or_default();
        match &self.state.detail {
            Detail::None => format!("{repo}:{}:list", self.state.pulls),
            Detail::Item { value, pull } => {
                format!("{repo}:{pull}:{}", value.number.unwrap_or_default())
            }
            Detail::CreatePr { head, .. } => format!("{repo}:create:{head}"),
        }
    }

    pub(crate) fn view(&self, busy: bool) -> View {
        let identity = self.provider.identity();
        let mut sidebar = Vec::new();
        if self.state.context.workspace.is_none() {
            sidebar.push(W::muted(format!(
                "Open a workspace to see {} issues.",
                identity.name
            )));
        } else if self.state.repos.is_empty() {
            sidebar.push(W::muted(format!(
                "No {} remote found in this workspace.",
                identity.remote_name
            )));
        }
        if let Ok(repo) = self.repo() {
            sidebar.extend([
                W::Select {
                    on_change: Some("repository".into()),
                    id: "remote".into(),
                    label: "Repository".into(),
                    value: repo.remote.clone(),
                    options: self
                        .state
                        .repos
                        .iter()
                        .map(|r| (r.remote.clone(), format!("{} ({})", r.slug(), r.remote)))
                        .collect(),
                },
                W::muted(format!("Branch: {}", self.state.branch)),
                W::row(
                    L::Wrap,
                    vec![
                        W::button("issues", "Issues").selected(!self.state.pulls),
                        W::button("pulls", identity.reviews_title).selected(self.state.pulls),
                    ],
                ),
                W::input("query", "Filter loaded items", &self.state.query).input_options(
                    "Search by title or number…",
                    "Filters the loaded results only.",
                    Some("filter"),
                ),
            ]);
            let needle = self.state.query.to_lowercase();
            let items: Vec<_> = self
                .state
                .items
                .iter()
                .filter(|item| {
                    self.state.pulls
                        || item
                            .number
                            .is_none_or(|number| !self.issue_finished(&repo, number))
                })
                .filter(|item| {
                    format!("{} {}", item.number.unwrap_or_default(), item.title.clone())
                        .to_lowercase()
                        .contains(&needle)
                })
                .collect();
            if items.is_empty() && !busy {
                sidebar.push(W::muted(if self.state.query.is_empty() {
                    "No open items in the loaded results."
                } else {
                    "No matching items. Try another title or number."
                }));
            }
            for item in items {
                let number = item.number.unwrap_or_default();
                let selected = matches!(&self.state.detail, Detail::Item { value, pull } if *pull == self.state.pulls && value.number == Some(number));
                let current =
                    self.state.pulls && item.source.branch.as_deref() == Some(&self.state.branch);
                sidebar.push(W::Button {
                    id: format!("item:{number}"),
                    label: item.title.clone(),
                    enabled: true,
                    style: ButtonStyle {
                        selected,
                        description: format!(
                            "#{number}{}",
                            if current { " · current branch" } else { "" }
                        ),
                        badges: if self.state.pulls {
                            Vec::new()
                        } else {
                            issue_badges(item)
                        },
                        ..Default::default()
                    },
                });
            }
            if self.state.more {
                sidebar.push(W::button("more", "Load more"));
            }
            sidebar.extend([
                W::Separator,
                W::row(
                    L::Wrap,
                    vec![
                        W::button("refresh", "Refresh"),
                        W::button("new_pr", format!("Create {}…", identity.review))
                            .styled(B::Primary),
                    ],
                ),
            ]);
            sidebar.push(W::muted(if self.automation_enabled() {
                "ai:ready queue · managed by Agents"
            } else {
                "Queue paused"
            }));
            sidebar.push(W::button(
                "automation_toggle",
                if self.automation_enabled() {
                    "Pause issue queue"
                } else {
                    "Enable issue queue"
                },
            ));
            let cooldown = self.queue_cooldown_remaining();
            if let Some(remaining) = cooldown {
                sidebar.push(W::muted(format!(
                    "{} rate limit · retry in {}",
                    identity.name,
                    countdown(remaining)
                )));
            }
            sidebar.push(W::Button {
                id: "automation_sync".into(),
                label: "Sync issue queue now".into(),
                enabled: !busy && self.automation_enabled() && cooldown.is_none(),
                style: ButtonStyle::default(),
            });
            sidebar.push(W::muted(format!(
                "See Agents for worktree paths, sessions, and {}s.",
                identity.review
            )));
            let pending = self
                .state
                .stored
                .cleanup
                .iter()
                .filter(|i| Some(&i.workspace) == self.state.context.workspace.as_ref())
                .count();
            if pending > 0 {
                sidebar.push(W::status(
                    format!("{pending} pending branch cleanup operation(s)"),
                    TextRole::Warning,
                ));
                sidebar.push(W::button("cleanup", "Check merge and cleanup"));
            }
        }
        sidebar.push(W::Separator);
        sidebar.push(W::muted(self.provider.connection_label()));
        sidebar.push(W::button("host.credentials", "Manage connection…").styled(B::Quiet));
        if !self.state.notice.is_empty() {
            sidebar.push(W::status(
                &self.state.notice,
                if self.state.notice_error {
                    TextRole::Error
                } else {
                    TextRole::Success
                },
            ));
        }
        let base = self.state.metadata.preferred_base.clone();
        let mut view = View {
            generation: self.state.context.generation,
            title: identity.name.into(),
            form: self.form_key(),
            sidebar,
            detail: Vec::new(),
            busy,
            reveal_detail: false,
        };
        match &self.state.detail {
            Detail::None => (),
            Detail::Item { value, pull } => {
                let number = value.number.unwrap_or_default();
                view.title = format!("#{number} {}", value.title);
                view.detail.extend([
                    W::muted(self.repo().map(|r| r.slug()).unwrap_or_default()),
                    W::row(
                        L::Wrap,
                        vec![
                            W::status(&value.state, TextRole::Success),
                            W::muted(format!("Opened by {}", value.author)),
                            W::Link {
                                label: format!("Open on {}", identity.name),
                                url: value.url.clone().unwrap_or_default(),
                            },
                        ],
                    ),
                    W::row(
                        L::Card,
                        vec![
                            W::heading("About this item"),
                            W::Markdown {
                                text: value.body.clone().unwrap_or_default(),
                            },
                        ],
                    ),
                ]);
                if *pull {
                    let mut review = vec![
                        W::heading("Review & merge"),
                        W::muted(format!(
                            "{} → {} · head {}",
                            value.source.branch.as_deref().unwrap_or_default(),
                            value.target.branch.as_deref().unwrap_or_default(),
                            value.source.sha.as_deref().unwrap_or_default()
                        )),
                        W::Checkbox {
                            id: "delete".into(),
                            label: "Delete branches after merge".into(),
                            checked: false,
                        },
                    ];
                    if self.state.metadata.deletes_merged_branches {
                        review.push(W::muted(format!(
                            "{} also has automatic branch deletion enabled for this repository.",
                            identity.name
                        )));
                    }
                    review.push(W::Button {
                        id: "merge".into(),
                        label: "Auto-merge (squash)".into(),
                        enabled: value.is_open() && value.draft != Some(true),
                        style: focus_addon_sdk::ButtonStyle {
                            role: B::Primary,
                            ..Default::default()
                        },
                    });
                    view.detail.push(W::row(L::Card, review));
                } else {
                    view.detail.push(W::row(
                        L::Card,
                        vec![
                            W::heading("Start working on this issue"),
                            W::row(
                                L::Columns,
                                vec![
                                    W::input("branch", "Branch name", format!("issue-{number}")),
                                    W::input("base", "Base branch", &base),
                                ],
                            ),
                            W::Checkbox {
                                id: "reuse".into(),
                                label: "Reuse existing branch".into(),
                                checked: false,
                            },
                            W::button("branch", "Create issue branch & checkout")
                                .styled(B::Primary),
                        ],
                    ));
                    view.detail
                        .push(W::row(L::Card, self.issue_assistant_widgets()));
                }
            }
            Detail::CreatePr { head, title, body } => {
                view.title = format!("Create {}", identity.review);
                let remote = self
                    .repo()
                    .map(|r| format!("{} ({})", r.remote, r.slug()))
                    .unwrap_or_default();
                view.detail.push(W::row(
                    L::Card,
                    vec![
                        W::heading("Share your changes"),
                        W::muted(format!("Push {head} to {remote}")),
                        W::input("base", "Base branch", base),
                        W::input("title", "Title", title).input_options(
                            "A short summary of your change",
                            "",
                            None,
                        ),
                        W::Input {
                            id: "body".into(),
                            label: "Description".into(),
                            value: body.clone(),
                            multiline: true,
                            options: focus_addon_sdk::InputOptions {
                                placeholder: "What changed, and how did you check it?".into(),
                                help: "Markdown is supported. Your draft is kept while navigating."
                                    .into(),
                                ..Default::default()
                            },
                        },
                        W::button("create_pr", format!("Push & create {}", identity.review))
                            .styled(B::Primary),
                    ],
                ));
            }
        }
        if !view.detail.is_empty() {
            if busy {
                view.detail.insert(0, W::muted("Working…"));
            }
            if !self.state.notice.is_empty() {
                view.detail.push(W::status(
                    &self.state.notice,
                    if self.state.notice_error {
                        TextRole::Error
                    } else {
                        TextRole::Success
                    },
                ));
            }
        }
        if let Some(draft) = self.state.drafts.get(&view.form) {
            restore_draft(&mut view.detail, draft);
        }
        view
    }
}

fn restore_draft(
    widgets: &mut [W],
    values: &std::collections::BTreeMap<String, serde_json::Value>,
) {
    for widget in widgets {
        match widget {
            W::Input { id, value, .. } => {
                if let Some(text) = values.get(id).and_then(|v| v.as_str()) {
                    *value = text.into();
                }
            }
            W::Checkbox { id, checked, .. } => {
                if let Some(value) = values.get(id).and_then(|v| v.as_bool()) {
                    *checked = value;
                }
            }
            W::Row { children, .. } => restore_draft(children, values),
            _ => (),
        }
    }
}
