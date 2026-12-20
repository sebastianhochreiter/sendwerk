// Waits for a CodeRabbit review of the current PR head commit and decides
// whether findings are clean/minor or blocking. Used by the coderabbit-gate
// workflow with pull_request_target (no PR code is executed).
//
// Usage: node scripts/ci/coderabbit_gate.mjs <owner/repo> <pr> <head-sha> [timeout-seconds]
// Auth: GITHUB_TOKEN with issues:write, pull-requests:write, contents:read.

const BOT = "coderabbitai[bot]";
const NON_BLOCKING = new Set(["minor", "low", "nitpick", "trivial"]);
const BLOCKING = new Set(["critical", "major", "high", "medium", "blocker"]);

export function inlineSeverity(body) {
  // CodeRabbit puts an icon <picture> element inside the bold badge, e.g.
  // "**<picture>…</picture> Minor** · …", so strip markup before matching.
  const text = String(body || "").replace(/<[^>]*>/g, " ");
  const match = text.match(
    /\*\*\s*(Critical|Major|High|Medium|Minor|Low|Nitpick|Trivial|Blocker)\s*\*\*/i,
  );
  return match ? match[1].toLowerCase() : null;
}

// Lines such as "- **Minor · reliability · inferred:** ..." in the summary.
export function summaryBlockingLines(body) {
  return String(body || "")
    .split("\n")
    .filter((line) => /^\s*-\s*\*\*(Critical|Major|High|Blocker)\b/i.test(line));
}

// reviews/comments are GitHub API objects for the same head commit.
export function evaluate({ headSha, reviews, comments, summary }) {
  const botReviews = reviews.filter(
    (review) => review.user?.login === BOT && review.commit_id === headSha,
  );
  if (botReviews.length === 0) return { done: false };
  const reviewIds = new Set(botReviews.map((review) => review.id));
  const findings = [];
  for (const comment of comments) {
    if (!reviewIds.has(comment.pull_request_review_id)) continue;
    const severity = inlineSeverity(comment.body);
    const blocking = severity === null || !NON_BLOCKING.has(severity);
    findings.push({
      severity: severity || "unknown",
      path: comment.path,
      line: comment.line ?? comment.original_line ?? null,
      blocking,
      body: String(comment.body || "").replace(/\s+/g, " ").slice(0, 240),
    });
  }
  if (summary && String(summary).includes(`"coveredCommitId":"${headSha}"`)) {
    for (const line of summaryBlockingLines(summary)) {
      findings.push({ severity: "summary", path: "(summary)", blocking: true, body: line.trim() });
    }
  }
  return { done: true, findings, blocking: findings.some((item) => item.blocking) };
}

async function api(url, options = {}) {
  const response = await fetch(url, {
    ...options,
    headers: {
      Accept: "application/vnd.github+json",
      Authorization: `Bearer ${process.env.GITHUB_TOKEN}`,
      "X-GitHub-Api-Version": "2022-11-28",
      ...(options.headers || {}),
    },
  });
  if (!response.ok) {
    throw new Error(`${options.method || "GET"} ${url} -> ${response.status} ${await response.text()}`);
  }
  return response.json();
}

async function all(url) {
  const items = [];
  for (let page = 1; page <= 10; page++) {
    const sep = url.includes("?") ? "&" : "?";
    const chunk = await api(`${url}${sep}per_page=100&page=${page}`);
    items.push(...chunk);
    if (chunk.length < 100) break;
  }
  return items;
}

async function main() {
  const [repo, pr, headSha, timeoutArg] = process.argv.slice(2);
  if (!repo || !pr || !headSha) {
    console.error("usage: coderabbit_gate.mjs <owner/repo> <pr> <head-sha> [timeout-seconds]");
    process.exit(2);
  }
  const timeoutSeconds = Number(timeoutArg || 5400);
  const base = `https://api.github.com/repos/${repo}`;
  const pull = await api(`${base}/pulls/${pr}`);
  // CodeRabbit refuses to review bot-authored pull requests (Dependabot and
  // similar) and answers the trigger with "Review skipped." even when a human
  // posts it. For those PRs an explicit skip counts as an answered review; the
  // normal CI checks still gate the change.
  const authorIsBot = String(pull.user?.login || "").endsWith("[bot]");

  // Ask for a review once per head commit. A marker prevents duplicate comments
  // when the workflow is re-run.
  const marker = `<!-- sendwerk-coderabbit-gate:${headSha} -->`;
  const issueComments = await all(`${base}/issues/${pr}/comments`);
  const existing = issueComments.find((comment) => String(comment.body || "").includes(marker));
  let requestAt = existing ? existing.created_at : null;
  if (!existing) {
    // CodeRabbit ignores trigger comments written by bot accounts, so the
    // comment must be posted as a human account (CODERABBIT_TRIGGER_TOKEN).
    const trigger = process.env.CODERABBIT_TRIGGER_TOKEN;
    if (!trigger) {
      console.error("CODERABBIT_TRIGGER_TOKEN is not set; CodeRabbit ignores bot comments.");
      process.exit(1);
    }
    const created = await api(`${base}/issues/${pr}/comments`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${trigger}` },
      body: JSON.stringify({ body: `@coderabbitai review\n\n${marker}` }),
    });
    requestAt = created.created_at;
    console.log(`requested CodeRabbit review for ${headSha}`);
  } else {
    console.log(`CodeRabbit review already requested for ${headSha}`);
  }

  const deadline = Date.now() + timeoutSeconds * 1000;
  let attempt = 0;
  while (Date.now() < deadline) {
    attempt++;
    const reviews = await all(`${base}/pulls/${pr}/reviews`);
    const completed = reviews.some(
      (review) => review.user?.login === BOT && review.commit_id === headSha,
    );
    const current = await all(`${base}/issues/${pr}/comments`);
    if (!completed && authorIsBot && requestAt) {
      const skipped = current.some(
        (comment) =>
          comment.user?.login === BOT &&
          String(comment.body || "").includes("Review skipped.") &&
          Date.parse(comment.created_at) >= Date.parse(requestAt),
      );
      if (skipped) {
        console.log(`CodeRabbit explicitly skipped bot-authored PR #${pr}; CI checks still gate it.`);
        process.exit(0);
      }
    }
    let summary = null;
    if (completed) {
      const comments = await all(`${base}/pulls/${pr}/comments`);
      summary =
        (current.find(
          (comment) =>
            comment.user?.login === BOT &&
            String(comment.body || "").includes(`"coveredCommitId":"${headSha}"`),
        ) || {}).body || null;
      const result = evaluate({ headSha, reviews, comments, summary });
      if (result.done) {
        if (result.findings.length === 0) {
          console.log(`CodeRabbit reviewed ${headSha}: clean, no findings.`);
          process.exit(0);
        }
        for (const finding of result.findings) {
          console.error(`- [${finding.severity}] ${finding.path}${finding.line ? `:${finding.line}` : ""}`);
        }
        if (!result.blocking) {
          console.log(`CodeRabbit reviewed ${headSha}: only minor findings, merge allowed.`);
          process.exit(0);
        }
        console.error(`CodeRabbit found blocking issues on ${headSha}; fix them or request a follow-up review.`);
        process.exit(1);
      }
    }
    if (attempt === 1) console.log("waiting for CodeRabbit review ...");
    await new Promise((resolve) => setTimeout(resolve, 15000));
  }
  console.error(`timed out after ${timeoutSeconds}s waiting for a CodeRabbit review of ${headSha}`);
  process.exit(1);
}

if (import.meta.url === `file://${process.argv[1]}`) {
  main().catch((error) => {
    console.error(error);
    process.exit(1);
  });
}
