import test from "node:test";
import assert from "node:assert/strict";
import { evaluate, inlineSeverity, summaryBlockingLines } from "./coderabbit_gate.mjs";

const head = "a".repeat(40);
const bot = { login: "coderabbitai[bot]" };
const review = { id: 1, user: bot, commit_id: head };
const comment = (body, extra = {}) => ({
  pull_request_review_id: 1,
  path: "src/lib.rs",
  line: 10,
  body,
  ...extra,
});

test("severity badge is read from the CodeRabbit comment", () => {
  assert.equal(inlineSeverity("**Minor** · **Functional Correctness** · **Quick win**"), "minor");
  assert.equal(inlineSeverity("**⚠️ Critical** something"), null);
  assert.equal(inlineSeverity("**Major** · Security"), "major");
  assert.equal(
    inlineSeverity("**<picture><img src=\"x\" alt=\"\"></picture> Minor** · **Stability**"),
    "minor",
  );
});

test("summary blocking lines are detected", () => {
  const body = "- **Minor · reliability:** ok\n- **Major · security:** bad\n- **Critical:** worse";
  assert.equal(summaryBlockingLines(body).length, 2);
});

test("no review yet for this commit", () => {
  assert.deepEqual(evaluate({ headSha: head, reviews: [], comments: [] }), { done: false });
});

test("review of an older commit does not count", () => {
  const old = { ...review, commit_id: "b".repeat(40) };
  assert.equal(evaluate({ headSha: head, reviews: [old], comments: [] }).done, false);
});

test("clean review passes", () => {
  const result = evaluate({ headSha: head, reviews: [review], comments: [] });
  assert.equal(result.done, true);
  assert.equal(result.blocking, false);
});

test("minor findings pass", () => {
  const result = evaluate({
    headSha: head,
    reviews: [review],
    comments: [comment("**Minor** · **Quick win**"), comment("**Nitpick**")],
  });
  assert.equal(result.blocking, false);
  assert.equal(result.findings.length, 2);
});

test("major, critical and unknown findings block", () => {
  for (const body of ["**Major** · **Security**", "**Critical** maybe", "no badge at all"]) {
    const result = evaluate({ headSha: head, reviews: [review], comments: [comment(body)] });
    assert.equal(result.blocking, true, body);
  }
});

test("summary only counts for this commit", () => {
  const minor = `- **Minor:** fine\n<!-- final_review_risk_coverage:{"coveredCommitId":"${head}"} -->`;
  assert.equal(
    evaluate({ headSha: head, reviews: [review], comments: [], summary: minor }).blocking,
    false,
  );
  const major = `- **Major:** bad\n<!-- final_review_risk_coverage:{"coveredCommitId":"${head}"} -->`;
  assert.equal(
    evaluate({ headSha: head, reviews: [review], comments: [], summary: major }).blocking,
    true,
  );
  const stale = `- **Major:** old\n<!-- final_review_risk_coverage:{"coveredCommitId":"${"c".repeat(40)}"} -->`;
  assert.equal(evaluate({ headSha: head, reviews: [review], comments: [], summary: stale }).blocking, false);
});
