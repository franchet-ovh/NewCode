use crate::{
    App, Cleanup, Detail, ErrorKind, Item, Listing, NewReview, Provider, Repo, ReviewContent,
    api::{Host, git, read},
};
use focus_addon_sdk::{Action, GitOperation};

fn check_push_destination(
    provider: &dyn Provider,
    host: &mut impl Host,
    generation: u64,
    repo: &Repo,
) -> Result<(), String> {
    let url = read(
        host,
        generation,
        &["remote", "get-url", "--push", &repo.remote],
    )?;
    let actual = provider
        .parse_remote(&repo.remote, url.trim())
        .ok_or("The selected remote pushes outside the selected repository")?;
    if !actual.scope().eq_ignore_ascii_case(&repo.scope()) {
        return Err("This remote has a different push repository. Select or configure a remote with matching fetch/push repositories.".into());
    }
    Ok(())
}

impl App {
    pub(crate) fn prepare_pr(&mut self, host: &mut impl Host) -> Result<(), String> {
        let head = read(
            host,
            self.state.context.generation,
            &["rev-parse", "--abbrev-ref", "HEAD"],
        )?
        .trim()
        .to_owned();
        if head == "HEAD" || head.is_empty() {
            return Err("Checkout a branch before creating a review request".into());
        }
        let commit = read(
            host,
            self.state.context.generation,
            &["log", "-1", "--format=%s%n%b"],
        )?;
        let (title, body) = commit
            .trim()
            .split_once('\n')
            .unwrap_or((commit.trim(), ""));
        let repo = self.repo()?;
        let base = self.state.metadata.preferred_base.clone();
        let range = format!("{}/{base}..HEAD", repo.remote);
        let body = read(
            host,
            self.state.context.generation,
            &["log", "--max-count=50", "--format=%s%n%b", &range, "--"],
        )
        .unwrap_or_else(|_| body.into());
        self.state.detail = Detail::CreatePr {
            head,
            title: title.into(),
            body: body.trim().into(),
        };
        Ok(())
    }
    pub(crate) fn create_pr(
        &mut self,
        host: &mut impl Host,
        action: &Action,
    ) -> Result<(), String> {
        let repo = self.repo()?;
        let Detail::CreatePr { head, .. } = &self.state.detail else {
            return Err("Open the review form first".into());
        };
        let head = head.clone();
        let base = action.text("base");
        let title = action.text("title");
        let mut body = action.text("body");
        if title.trim().is_empty() || base.trim().is_empty() {
            return Err("Title and base branch are required".into());
        }
        if head == base {
            return Err("Head and base must be different branches".into());
        }
        check_push_destination(
            self.provider.as_ref(),
            host,
            self.state.context.generation,
            &repo,
        )?;
        if read(
            host,
            self.state.context.generation,
            &["rev-parse", "--abbrev-ref", "HEAD"],
        )?
        .trim()
            != head
        {
            return Err("Current branch changed. Open the review form again.".into());
        }
        self.call(host, |provider, cx| provider.branch(cx, &repo, &base))?;
        git(
            host,
            self.state.context.generation,
            GitOperation::Push {
                remote: repo.remote.clone(),
                branch: head.clone(),
            },
        )?;
        let existing = self.call(host, |provider, cx| {
            provider.list(
                cx,
                &repo,
                Listing::Branch {
                    name: &head,
                    open_only: true,
                },
                1,
            )
        })?;
        if self.provider.capabilities().require_same_repository_review
            && (existing.items.len() > 1
                || existing
                    .items
                    .first()
                    .is_some_and(|review| !review.in_repository(&repo)))
        {
            return Err("Multiple or fork review requests match this branch".into());
        }
        if let Some(review) = existing.items.first() {
            let number = review.number.ok_or("Invalid review request response")?;
            let value = self.pull_by_number(host, &repo, number)?;
            self.state.detail = Detail::Item {
                value: Box::new(value),
                pull: true,
            };
            self.state.notice = format!(
                "Branch pushed. Its existing {} is open.",
                self.provider.identity().review
            );
            return Ok(());
        }
        if let Some(number) = self
            .state
            .stored
            .associations
            .get(&self.association(&repo, &head))
        {
            let closes = format!("Closes #{number}");
            if !body.contains(&closes) {
                body = format!("{}\n\n{closes}", body.trim()).trim().into();
            }
        }
        let value = self.call(host, |provider, cx| {
            provider.create_review(
                cx,
                &repo,
                NewReview {
                    content: ReviewContent {
                        title: &title,
                        body: &body,
                    },
                    source: &head,
                    target: &base,
                    draft: false,
                },
            )
        })?;
        self.state.detail = Detail::Item {
            value: Box::new(value),
            pull: true,
        };
        self.state.notice = format!("{} created.", self.provider.identity().review_title);
        Ok(())
    }
    pub(crate) fn issue_branch(
        &mut self,
        host: &mut impl Host,
        action: &Action,
    ) -> Result<(), String> {
        self.prepare_issue_branch(host, action, true)
    }
    pub(crate) fn prepare_issue_branch(
        &mut self,
        host: &mut impl Host,
        action: &Action,
        checkout: bool,
    ) -> Result<(), String> {
        let repo = self.repo()?;
        let Detail::Item { value, pull: false } = &self.state.detail else {
            return Err("Select an issue first".into());
        };
        let number = value.number.ok_or("Invalid issue")?;
        let issue = value.clone();
        let name = action.text("branch");
        let base = action.text("base");
        // Use Git's own branch-name validator before making a remote change.
        read(
            host,
            self.state.context.generation,
            &["check-ref-format", "--branch", &name],
        )?;
        read(
            host,
            self.state.context.generation,
            &["check-ref-format", "--branch", &base],
        )?;
        if name == base || name == self.state.metadata.default_branch {
            return Err("Choose a new branch name different from the base/default branch".into());
        }
        match self.call(host, |provider, cx| provider.branch(cx, &repo, &name)) {
            Ok(_) if !action.checked("reuse") => {
                return Err(
                    "This branch already exists. Select ‘Reuse existing branch’ to checkout it."
                        .into(),
                );
            }
            Ok(_) => (),
            Err(error) if error.kind == ErrorKind::Missing => {
                let base = self.call(host, |provider, cx| provider.branch(cx, &repo, &base))?;
                self.call(host, |provider, cx| {
                    provider.create_issue_branch(cx, &repo, &issue, &name, &base)
                })?;
            }
            Err(error) => return Err(error.into()),
        }
        // Remember association even if the checkout is cancelled or a fetch fails.
        self.state
            .stored
            .associations
            .insert(self.association(&repo, &name), number);
        self.store()?;
        if !checkout {
            return Ok(());
        }
        git(
            host,
            self.state.context.generation,
            GitOperation::Fetch {
                remote: repo.remote.clone(),
                branch: name.clone(),
            },
        )?;
        git(
            host,
            self.state.context.generation,
            GitOperation::Checkout {
                branch: name.clone(),
                remote: repo.remote,
            },
        )?;
        self.state.branch = name;
        self.state.notice = "Issue branch checked out.".into();
        Ok(())
    }
    pub(crate) fn merge(&mut self, host: &mut impl Host, action: &Action) -> Result<(), String> {
        let repo = self.repo()?;
        let Detail::Item { value, pull: true } = &self.state.detail else {
            return Err("Select a review request first".into());
        };
        let number = value.number.ok_or("Invalid review request")?;
        let expected = value
            .source
            .sha
            .clone()
            .filter(|sha| !sha.is_empty())
            .ok_or("Missing review head SHA")?;
        let value = self.pull_by_number(host, &repo, number)?;
        if value.source.sha.as_deref() != Some(&expected) {
            self.state.detail = Detail::Item {
                value: Box::new(value),
                pull: true,
            };
            return Err(
                "The review head changed. Review the new head before requesting merge again."
                    .into(),
            );
        }
        if value.merged {
            return Err("This review request is already merged".into());
        }
        let branch = value.source.branch.clone().ok_or("Missing source branch")?;
        let base = value.target.branch.clone().ok_or("Missing target branch")?;
        let cleanup = action.checked("delete");
        if cleanup
            && (!value.source.belongs_to(&repo.slug())
                || branch == self.state.metadata.default_branch
                || branch == base)
        {
            return Err("Automatic branch cleanup is available only for a non-default branch in this repository".into());
        }
        self.request_merge(host, &repo, &value, &expected)?;
        if cleanup {
            let record = Cleanup {
                repo: repo.clone(),
                workspace: self
                    .state
                    .context
                    .workspace
                    .clone()
                    .ok_or("Open a workspace")?,
                number,
                branch,
                sha: expected,
                base,
                local_done: false,
                remote_done: false,
            };
            self.state.stored.cleanup.retain(|item| {
                !(item.repo == repo && item.number == number && item.workspace == record.workspace)
            });
            self.state.stored.cleanup.push(record);
            self.store()?;
        }
        self.state.notice = format!(
            "Merge requested. {} will apply its checks and protection rules.",
            self.provider.identity().name
        );
        self.check_cleanup(host)?;
        let value = self.pull_by_number(host, &repo, number)?;
        self.state.detail = Detail::Item {
            value: Box::new(value),
            pull: true,
        };
        Ok(())
    }
    pub(crate) fn request_merge(
        &mut self,
        host: &mut impl Host,
        repo: &Repo,
        value: &Item,
        expected: &str,
    ) -> Result<(), String> {
        if expected.is_empty() || value.source.sha.as_deref() != Some(expected) {
            return Err("The review head is missing or changed".into());
        }
        Ok(self.call(host, |provider, cx| {
            provider.merge(cx, repo, value, expected)
        })?)
    }
    pub(crate) fn check_cleanup(&mut self, host: &mut impl Host) -> Result<(), String> {
        if self.state.stored.cleanup.is_empty() {
            return Ok(());
        }
        let mut pending = self.state.stored.cleanup.clone();
        for item in &mut pending {
            if Some(&item.workspace) != self.state.context.workspace.as_ref()
                || !self.state.repos.contains(&item.repo)
            {
                continue;
            }
            let value = self.pull_by_number(host, &item.repo, item.number)?;
            if !value.merged {
                continue;
            }
            if value.source.sha.as_deref() != Some(&item.sha)
                || !value.cleanup_ready
                || (self.provider.capabilities().require_same_repository_review
                    && (!value.in_repository(&item.repo)
                        || value.source.branch.as_deref() != Some(&item.branch)
                        || value.target.branch.as_deref() != Some(&item.base)))
            {
                self.state.notice =
                    "Cleanup pending: review head changed after the merge request; branches were kept."
                        .into();
                continue;
            }
            let metadata = self.call(host, |provider, cx| provider.repository(cx, &item.repo))?;
            if metadata.default_branch == item.branch || item.branch == item.base {
                self.state.notice =
                    "Cleanup skipped: branch is now the default/base branch.".into();
                continue;
            }
            if !item.remote_done {
                match self.call(host, |provider, cx| {
                    provider.branch(cx, &item.repo, &item.branch)
                }) {
                    Err(error) if error.kind == ErrorKind::Missing => item.remote_done = true,
                    Err(error) => return Err(error.into()),
                    Ok(branch) if branch.sha.as_deref() != Some(&item.sha) => {
                        self.state.notice =
                            "Cleanup pending: remote branch has new commits; kept it.".into();
                        continue;
                    }
                    Ok(_) => {
                        if let Err(error) = check_push_destination(
                            self.provider.as_ref(),
                            host,
                            self.state.context.generation,
                            &item.repo,
                        ) {
                            self.state.notice = error;
                            continue;
                        }
                        match git(
                            host,
                            self.state.context.generation,
                            GitOperation::DeleteRemote {
                                remote: item.repo.remote.clone(),
                                branch: item.branch.clone(),
                                expected: item.sha.clone(),
                            },
                        ) {
                            Ok(_) => item.remote_done = true,
                            Err(error) => {
                                self.state.notice = format!("Remote cleanup pending: {error}");
                                continue;
                            }
                        }
                    }
                }
            }
            if !item.local_done {
                let refs = read(
                    host,
                    self.state.context.generation,
                    &["show-ref", "--heads"],
                )?;
                if !refs.lines().any(|line| {
                    line.split_whitespace().nth(1) == Some(&format!("refs/heads/{}", item.branch))
                }) {
                    item.local_done = true;
                } else {
                    match git(
                        host,
                        self.state.context.generation,
                        GitOperation::DeleteLocal {
                            branch: item.branch.clone(),
                            expected: item.sha.clone(),
                            base: item.base.clone(),
                        },
                    ) {
                        Ok(_) => item.local_done = true,
                        Err(error) => self.state.notice = format!("Local cleanup pending: {error}"),
                    }
                }
            }
        }
        self.state.stored.cleanup = pending
            .into_iter()
            .filter(|i| !i.local_done || !i.remote_done)
            .collect();
        self.store()
    }
}
