---
layout: home
title: Chaos documentation
titleTemplate: false
hero:
  name: Chaos
  text: "Which bugs would your tests miss?"
  tagline: "Chaos changes your code in small ways and runs your tests against each change. What no test notices is where they are weak. For Python, TypeScript, JavaScript, PHP and Rust."
  actions:
    - theme: brand
      text: Install Chaos
      link: /get-started/installation
    - theme: alt
      text: Do a first audit
      link: /get-started/first-audit
---

<div class="kn-frame">
<img src="./images/tui.png" alt="The start screen of chaos tui for a small shop: a score of 64, the weakest file to look at next, a table of 11 files with their scores, and a panel with what the tests of the selected file miss">
</div>
<div class="kn-caption">chaos tui opens on the score of the project, the file that needs a test most, and what its tests miss.</div>

## How it works

1. [Find the weakest files](./guides/triage.md) with `chaos triage`.
2. [Audit one of them](./guides/audit.md) and read what its tests miss.
3. Add tests, and [check that they catch it](./guides/verify.md) with `chaos verify`.
4. [Ignore](./guides/ignore.md) what no test needs to catch, with a reason.

An agent can do the same in [Claude Code](./agents/claude-code.md) or over [MCP](./agents/mcp-server.md).

## Before you trust a score

The tests run as normal programs in a [copy of your project](./concepts/copy.md), so only audit code you trust. [Outcomes and score](./concepts/outcomes.md) says what is counted, and [Limits](./reference/limits.md) what Chaos cannot see.

[All pages](./README.md)
