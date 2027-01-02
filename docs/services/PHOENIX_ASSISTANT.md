---
title: "Phoenix, the chat in Labby's web page"
created: "2026-09-16"
updated: "2027-01-02"
---

# Phoenix, the chat in Labby's web page

Phoenix is the chat panel in Labby's web console. You talk to Claude, Codex or another agent there, see what it does as it happens, and say yes or no before it uses a tool that needs your approval. Labby never approves for you.

The agents run on the computer where Labby runs, in the working folder you choose in Phoenix settings. Each [machine](#other-machines) has its own. To set up accounts first, see [Run coding agents through Labby](AGENT_HOST.md#accounts).

You can link to a chat: a page of the web console whose address has `chat=<session URI>` opens Phoenix with that chat,
and `machine=<name>` names the linked machine it runs on, as in
`/?chat=ahp-session%3A%2F<id>&machine=attic`. Phoenix reads the address when the page
loads and then takes these parts out, so a reload doesn't open the chat again.
Other apps can use this to link to the chat they show.

**For people who work on the code:** Phoenix is an AHP client of the agent host (`/v1/agent-host`) and has no other server behind it. It keeps its copy of a chat up to date with the protocol's own reducers. It stops following a chat when it leaves it, so Labby can stop agents that nobody uses. After a dropped connection it connects anew with a new client ID and asks for the chat as it is now, and doesn't use AHP's own reconnect. A turn goes on while the connection is down, so Phoenix then looks for it by its ID (see [When the connection drops](#when-the-connection-drops)).

## Approvals and questions

The approval card shows all of the input that the host sends with the call: a
command, a path, the old and new text of an edit, each field in full. Long input
scrolls inside the card, which then gives its length, and the answers stay below
it. Input that its fields cannot show exactly, such as text that is not JSON or a
number too large for the browser, shows as it was sent. The card also lists the
file changes that a host announces for the call, with their old and new text when
the announcement holds it, and says so when no input came at all. It names
what the agent sent that it cannot show, such as an image or a link. Everything on it
is the agent's text and is never read as markup. Characters that draw nothing or
change the direction of text show by their code, such as `[U+202E]`. The row of the call in the timeline stays a one-line summary.

The buttons are the options that the host offers. An approval without options has
Approve and Deny, which answer without naming an option. Only Deny is there when the
host says that an approval [has to name an option](AGENT_HOST.md#answers-to-a-permission-question)
and offers none, or when none of its options approves in a way that Phoenix knows. The
card then says that the request can only be denied.
When no option denies, the card adds Deny, so every approval can be turned down.

A client that lends the agent a tool can ask that its result is looked at first (see
[What clients lend a session](AGENT_HOST.md#what-clients-lend-a-session)). The card of such a
result says that the tool already ran and shows the whole result above the input,
with whether the tool succeeded. Approve gives the agent the result. Deny keeps it
back, and the agent is told that it was refused. A call that was approved to run can
ask again this way.

An approval or a question comes into view once, a question first when both wait, and
the conversation then stays where you scroll it until the answer is given.
A button points to another one that arrives meanwhile, of either kind. An approval
goes from the panel while its answer is on the way. When the answer could not be
sent, or the host refuses it, the approval comes back and the reason is reported in
the chat it belongs to.

The panel also shows the approvals and questions of the session's other chats, which
are those of its subagents and any chat that another client added. Each says who asks:
the subagent by its name, or the chat by its title. The answer goes to the chat that
asked. They stand with the open chat's own, approvals before questions and each in the
order they came. They also show while the open chat is idle, since a subagent can go
on after the turn that started it, and they stay with that chat when a new one starts.
Phoenix reads them from the session's `inputNeeded` list, so it does not subscribe to
the other chats, and it does not show what is said in them.

The open chat is live: a turn that another client of the host starts there shows
as it runs, with its approvals and questions, and can be steered, stopped and
answered in Phoenix. What another client answers goes from the panel. A chat that
another client closes stops waiting for its turn, keeps its transcript and takes no
more messages, also when other chats of its session go on.
The panel's title is the name the host has for the open chat. It follows a new name from
the agent or another client, except while the title is being typed. A name given to a new
chat before its first message is saved when that message starts the chat.
A closed panel watches the chat only while a turn it sent itself runs.

Closing the panel gives the keyboard back to the control it was opened from, unless it
has moved on. Up to 900 pixels wide, the panel covers the page, so its link to Labby's
settings also closes it. The thread menu says that there are no threads only once the
host has listed them. Until then it says that they are loading, or why they could not be
read, next to the ones listed before.

When an agent asks you something, you pick from its choices, type an
answer where the agent allows one, or decline. When an answer misses something the
agent requires, the host asks again and says what, with the answers kept. When the host
refuses an answer, the question stays open with what was typed and says why. A link that the agent asks
to have opened shows its whole address and site, and you open it and
say so, or decline. Phoenix does not open one that is no web address or that
has a name or password in it.

## Choose the agent and its settings

One button in the composer names the agent and its model, and opens every
setting that agent offers: account, model, effort, mode and any option of its
own. The names and choices are the agent's; Phoenix lists none itself.

- **Before a chat**, the choices come from `resolveSessionConfig`. An agent
  tells the host its settings only when a session starts, so until its first
  chat there is only the account to choose. A setting left on "Agent's default"
  is not sent. Phoenix keeps the picks for each agent until the page is closed.
- **During a chat**, a pick changes the running session. The account can't change
  there. When the agent refuses a change, the setting goes back to its old value and
  Phoenix shows the agent's reason. Picking another agent starts a new chat with
  the next message.

**Threads** lists the chats of the host, each with its project, what it does now, and how
many lines differ in its folders (see [The session list](AGENT_HOST.md#the-session-list)). A chat
that starts while the list is open has them too, and after a dropped connection they are read again.
In the conversation, a command that failed shows what it put out, and its exit code in the
row of the call.

Access in Phoenix settings is the agent's `mode` setting, by the agent's own name for
it: the open chat's mode, or, while the next message starts a new chat, the mode that
one starts with. It follows changes, also those the agent makes. It reads "Agent's
default" when nothing is picked for a new chat and "Not reported" when the host gives
no value for the open one. The row is left out when the agent has no `mode` setting or
the host has not told of one yet.

## Other machines

**Threads** also lets you pick a linked Labby or a [device](AGENT_HOST.md#devices),
when there is one. Phoenix then shows the chats there and starts new ones there. Each machine
has a connection, chats, drafts, agent settings and a working folder of its own. When a
machine cannot be opened, the panel says why, and offers the sign-in for a linked Labby, also
when it went away while the panel was closed. The arrows at the top of a chat move it to
another machine, and a button then opens it there, without what was being written to another
chat there. See [Linked Labbys](AGENT_HOST.md#linked-labbys).

## File changes

A line over the composer counts the files that differ from the last commit in the folders of
the open chat, whoever changed them. It opens the list of them, and each file shows its changed
lines. **Discard changes** in an opened file puts that one file back, after a question that names
it and its folder and says that a new file is deleted. Nothing brings the changes back. The
button works once the file shows as it is now, so not while a new version is read or when the
file cannot be read. When the file changes while the question is open, Phoenix discards nothing and
asks to look again. When the host refuses, the question says why. Without an answer from the
host nobody knows whether the changes are gone: Phoenix says that, and asks for the list anew.
See [Changesets](AGENT_HOST.md#changesets) for what counts and what the host refuses.

A folder outside git is no error: the list says that there is nothing to compare its files with,
and there is no line over the composer when no folder of the chat is in a repository.

## When the connection drops

While a chat is open, idle or not, Phoenix opens a dropped connection again by itself
and then shows the chat as the host has it: what was said, what still waits for an
answer, and whether a turn runs. Until then the panel shows what it last had. After a second
it says that the connection is down, and the dot at the top shows Phoenix as unavailable.
What needs the host meanwhile says that Phoenix could not connect to it.

- It tries seven times, after waits that grow from half a second to 30 seconds, about a
  minute in all. A connection that drops again within 20 seconds goes on with the same
  tries. After the last one the panel says that the chat may be out of date. The next
  thing Phoenix asks of the host, such as opening the panel again, tries once more.
- Nothing is tried once the panel is closed, unless it waits for a turn it sent itself,
  or once another identity signs in.
- A message that was on its way stays in the transcript. When the host has its turn, the
  panel goes on with it, and nothing is sent twice. When the chat does not have it, the
  message goes back to the composer, and Phoenix asks to check the chat before it is sent
  again: a Labby that was restarted meanwhile reads the chat back from its agent and names
  the turns anew, so a message it has can look like one that never came. While the host
  cannot be reached nobody knows which, so the message keeps waiting for the next connection.
- A message whose turn the agent fails is in the chat too. It stays in the transcript
  with the reason, and does not go back to the composer.
- Guidance with a mention that the host refuses after another chat was opened comes back to
  the composer, with the reason, once its own chat is open again.
  When the host says nothing for 15 seconds, it comes back too, and Phoenix says that it may
  have arrived all the same.
- An answer to an approval or a question is not sent again: the approval comes back with
  the reason, and goes again if the host turns out to have the answer.

## Commands and mentions while typing

When the word at the cursor starts with a character that the host announces, `/` or `@`, Phoenix asks the agent host
what completes it (AHP `completions`, see [Agent host](AGENT_HOST.md)) and lists the
answer above the composer. It has no commands, files or agents of its own to
offer. The host answers a `/` that starts the message with the open chat's agent's own
commands. It answers an `@` with the files and folders where the chat works, and with
your other chats there (see [Mentions](AGENT_HOST.md#mentions)). There is no list for a
new chat, or for a path later in the message. The composer names `@` only where the host
announces it and there is a chat to complete it. Messages over 16,384 characters are not completed.

What is picked after an `@` goes with the message as an attachment, and shows as a chip over
the composer and at the message once it is sent.

- It goes for as long as its name stands in the text. Changing the name takes the
  attachment away, and pressing the chip takes the name out too. A name that is only typed
  attaches nothing.
- Phoenix puts a space after a file or a chat, unless one follows, and none after a
  folder: typing `/` goes on with what is in it. The space is no part of the name.
- A name with spaces is in quotes, `@"release notes.md"`, and can be typed that way. After a
  folder in quotes a `/` goes inside them.
- Characters that draw nothing or change the direction of text show by their code in the list
  and on the chip.
- A message that the host refuses comes back to the composer with what it named.

- Enter inserts the marked item, in place of the word at the cursor. The first item
  that goes on from that word is marked; the up and down arrow keys mark another. The name of
  a file or a folder counts without its path and quotes, so `@main` takes `src/main.rs`.
- The host also lists names that only contain the typed text. None of those is marked
  until an arrow key marks it, so Enter never swaps a word for a different one.
- Once the word is a listed item in full, nothing is marked, and Enter sends the message.
- Enter also sends when nothing is listed: no match, no answer yet, or no connection.
- Escape closes the list and keeps the message. Typing opens it again.
- While an input method composes text (Japanese, Chinese, Korean), Enter, Escape and the
  arrow keys belong to it: accepting a suggestion neither sends nor inserts anything.

## When Phoenix is not available

Phoenix never hides why it cannot run. It asks again each time the panel opens, and
says that it is connecting until it knows. The panel then shows one of these reasons:

| Reason | What to do |
| --- | --- |
| Labby does not run the agent host | Set up sign-in for the API, and use a build with the `gateway` feature |
| The sign-in lacks `lab:admin` | Sign in as an admin |
| The caller has no Claude or Codex account, and no other agent is configured | Follow the panel's **Open Agent accounts** link, add an account there and reopen Phoenix, or configure an agent that brings its own login |
| The caller's accounts could not be read | The panel shows the server's error |
| The host has no agents | Install `claude-agent-acp` or `codex-acp` for the user that runs Labby |
| The WebSocket was refused while ordinary requests work | Let the proxy in front of Labby pass WebSocket connections |
| The host did not answer within 15 seconds | Check that it can start in the Labby server's logs |

Phoenix cannot start code reviews, read account diagnostics or show MCP Apps inline.

## Rules the panel must keep

For people who work on the code:

- The composer remains editable while a turn is running.
- Submitting during an active turn steers that turn.
- User guidance sent while a turn is active appears in the visible transcript.
- A suggested prompt is sent at once and leaves the message being written in the composer, with what is attached to it.
- Editing a message copies its text into a new chat. Phoenix says that earlier messages and attachments do not come along.
- A new chat starts without the name of the chat before it. Escape while renaming keeps the old name.
- Attachment-only turns are valid.
- Pasting files into the composer adds them to the attachment tray.
- Assistant text, reasoning, tools, questions and errors appear at the point in the timeline where the host reported them.
- Consecutive calls of the same activity key collapse into one graph node. Details stay collapsed by default.
- Tool and event nodes are icon-only at rest; labels and details are available through labels for screen readers, on hover, and by opening them.
- Reasoning is available as the agent emits it, but collapsed by default. Labby never makes up reasoning that the agent didn't send.

`apps/web/lib/api/phoenix-agent-host-projection.ts` turns AHP chat state into the
messages and events the panel renders, in the host's order. A tool invoked between
two pieces of assistant text shows between them. A turn's start time comes from the
clock of the client that sent it, so it is shown with the message but never moves a
turn above an earlier one.

## Attachments

- PNG, JPEG and WebP images, and MP3, WAV, MP4 and WebM audio, up to 5 MiB each.
- UTF-8 text and code files up to 512 KiB, sent as text with the file name.

Phoenix refuses other binary files and says why, and never drops one silently. A turn requires text or at least one valid attachment, and takes
at most four; Phoenix says when it leaves out more. Files, folders and chats
[named with `@`](#commands-and-mentions-while-typing) do not count among those: they stay where
they are, and only their address goes with the message. The agent host refuses a message
over 4 MiB, so Phoenix checks the size of the whole message before it sends it.

## Context meter

Use the agent's own context report when the host passes one on. Otherwise sum the
latest input and output counters. The meter is hidden until a session reports
usage.

## What the tests check

For people who work on the code. The tests for Phoenix cover:

- multi-part assistant responses cannot lose their first chunk;
- chronological `text -> tool -> text` rendering;
- turns in the host's order, whatever clock their start times came from;
- reasoning remains collapsed in its chronological slot;
- consecutive identical calls group into one icon-only node;
- context usage parsing;
- attachment-only and text-file input conversion;
- Enter leaves a word alone unless the marked item goes on from it or an arrow key marked the item, and the menu lists only what the host answered;
- an approval card that shows the whole input of its call, with hidden characters by their code;
- a conversation that stays put while an approval or a question waits;
- the open chat's mode as Access in Phoenix settings, and no such row without one (`phoenix-agent-switch.test.tsx`);
- files, folders and chats named with `@`, which go and come back with their message (`phoenix-mentions.test.tsx`);
- the changes of a chat's folders, and a discard that asks first and never hits a newer edit (`phoenix-changes.test.tsx`);
- the chats of a linked machine, and why one cannot be opened (`phoenix-machines.test.tsx`);
- what each chat does and changed in the list, and how a command ended (`phoenix-activity.test.tsx`);
- a chat title that is saved only when it was changed;
- each unavailable reason in the table above;
- turns, approvals and questions of another client in the open chat (`phoenix-live-chat.test.tsx`);
- a dropped connection during a turn, in an idle chat, over and over, and to a host that stays away (same file);
- approvals and questions of a subagent, answered in its own chat, refused, during a dropped connection and in an idle chat (same file);
- approvals without options, or without one that denies (same file);
- a tool result that waits for approval, in the open chat and of a subagent (same file).

Tests in a real browser should also try pasting, steering a running turn, opening and closing details, where the keyboard focus goes, and a picture compared with the approved Phoenix mock.
