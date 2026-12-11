# Decides the merge-gate commit statuses for one pull request head.
#
# Input:  {head, labels: [name], comments, reviews, review_comments}
#         (comments, reviews and review_comments as the REST API returns them)
# Output: {codex: {state, description}, hold: {state, description}}

def codex: "chatgpt-codex-connector[bot]";
def hold_label: "no-auto-merge";

.head as $head
| ($head[0:10]) as $short

# The commit a Codex receipt or review names, when it is a prefix of the head.
| def on_head:
    [(.body // "") | capture("\\*\\*Reviewed commit:\\*\\* `(?<sha>[0-9a-f]{10,40})`") | .sha]
    | any(. as $sha | $head | startswith($sha));
  def clean: (.body // "") | test("Didn['’]t find any major issues");

  # Clean receipts may come as comments or reviews. Findings come as reviews and
  # inline comments; any other Codex comment (an error, a usage limit) is no review.
  ([.comments[], .reviews[]] | map(select(.user.login == codex and on_head and clean))) as $receipts
  # A Codex reply in an existing thread (an inline reply, or the empty-bodied
  # review GitHub creates for it) is conversation, not a finding.
| ([.review_comments[] | select(.user.login == codex and .original_commit_id == $head and .in_reply_to_id == null)]) as $inline
| ([.reviews[] | select(.user.login == codex and (.commit_id == $head or on_head)
     and ((.body // "") != "") and (clean | not))]) as $findings

| {
    codex:
      (if ($inline | length) > 0 or ($findings | length) > 0 then
         {state: "failure", description: "Codex has findings on \($short)"}
       elif ($receipts | length) > 0 then
         {state: "success", description: "Codex found no major issues on \($short)"}
       else
         {state: "pending", description: "Waiting for a Codex review of \($short)"}
       end),
    hold:
      (if (.labels | index(hold_label)) then
         {state: "failure", description: "Labelled \(hold_label)"}
       else
         {state: "success", description: "No hold label"}
       end)
  }
