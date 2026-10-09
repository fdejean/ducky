# Manual UI verification

Use the updated Ducky binary in a local desktop terminal. These checks are manual;
the automated suite uses isolated clipboard and provider fixtures.

## Token reporting

- [ ] Complete a Vibe turn. Input/output counts update when Vibe publishes usage,
      and completion does not count the same tokens again.
- [ ] Resume that Vibe chat and send another prompt. The session total increases
      only by newly consumed tokens, without adding the previous turn again.
- [ ] Complete a Cursor turn. If its CLI supplies no token counters, the footer
      and session usage panels say **not reported**, rather than zero.
- [ ] Check at an 80-column width. Vibe's context percentage remains labeled
      **context**; unavailable subscription quota remains unknown.

## Workspace consent and native CLI navigation

- [ ] Start Ducky in a workspace without saved consent, including at **80×24**.
      The question names the selected workspace. **No** is focused and **Don't ask
      again** is unchecked; Enter declines without starting a provider.
- [ ] Read the full consent text and buttons at 80×24, including in a long path.
      The disclosure says a native provider may remember trust for the folder or
      its Git repository and other worktrees even when Ducky's checkbox is off.
- [ ] Use **/trust**, choose **Yes**, then open an existing chat in its native CLI.
      Its recognized workspace question is handled using that consent. A changed
      or unrecognized native question remains available for you to answer.
- [ ] Restore a conversation in a different directory or choose its other checkout.
      Ducky asks about the selected location before opening or prewarming its CLI.
- [ ] Verify that workspace consent does not change the selected approval mode or
      sandbox. A native tool permission question still waits for your decision.
- [ ] Enter a native CLI, return with **Ctrl+B**, re-enter, then exit it normally.
      The transcript gains no routine opening, detached or closed status cards;
      actual launch, exit or refresh errors remain visible.
- [ ] During a provider turn, use **Ctrl+O** to take over in its native CLI, then
      return with **Ctrl+B**. The draft is preserved and no opening card is added.
- [ ] During a slow native startup, Ducky remains visible until provider content
      arrives. **Ctrl+B** still returns; a blank screen with only the return hint
      does not replace the chat.

## Images

- [ ] Copy an image or screenshot to the desktop clipboard. In Ducky, press
      **Ctrl+V**. An image attachment appears in the draft without sending it.
- [ ] Add a question about the image and send it. The provider describes something
      visible in the image, rather than merely acknowledging a filename.
- [ ] Paste an image and undo with **Ctrl+Z**. **Ctrl+Y** restores its chip.
      Undo again, then send ordinary text; the removed image is not included.
- [ ] Copy ordinary text, then press **Ctrl+V**. It pastes as text. A multiline
      paste stays one edit and does not submit its first line.
- [ ] During a running turn, paste an image into the next draft. The current turn
      keeps running and the attachment stays with the next message.
- [ ] Open a panel or dialog and press **Ctrl+V**. It does not add an invisible
      attachment to the draft underneath.

## Cursor and layout

- [ ] Type a draft, switch to another window, then return without typing. The
      composer cursor is visible in the same position, and the draft is unchanged.
- [ ] Repeat the window switch while a provider is answering.
- [ ] Open the native provider CLI and return with **Ctrl+B**. The composer cursor
      is visible again; switching windows still works.
- [ ] After a long answer, check that one blank row separates the transcript from
      the composer area. Repeat at an 80-column width.
- [ ] Shrink the terminal height. The gap gives way before the transcript becomes
      unusable, and borders and text do not overlap.

Native clipboard image access requires a local desktop connection. SSH and terminal
multiplexers must not read an unrelated clipboard on the remote host. The README
records provider support and alternatives for those environments.

## OpenCode 2

- [ ] Authenticate in OpenCode, then run `ducky doctor`. OpenCode 2.x appears
      alongside the other installed CLIs.
- [ ] Select `/model opencode/openai/gpt-6-luna` and send a short prompt. The
      answer streams under OpenCode and the footer names the selected model.
- [ ] Request a small file change in Ask mode. Allow once or reject; rejection
      leaves the file unchanged. Existing native saved permissions still apply.
- [ ] Switch to Plan mode and request a change. Files stay unchanged.
- [ ] Ask OpenCode to delegate a small task. Expand the child agent; its output
      and tools stay under that child and settle when it finishes.
- [ ] Enter the session's native CLI and send a short prompt there. Return with
      Ctrl+B; the native prompt and answer appear in Ducky's transcript.
- [ ] Continue in Ducky, then quit and use the printed `ducky --resume ID` command.
      The same native OpenCode conversation remains resumable.
- [ ] Paste an image and ask about its contents. The chosen model describes it.
- [ ] Repeat model selection and native return in an 80-column terminal. OpenCode
      account quota remains unknown, never an invented percentage.

## Cursor CLI

These checks consume authenticated Cursor requests. Run them only when live provider
verification is intended; automated tests use a static offline protocol fixture.

- [ ] Run `cursor-agent login`, then `ducky doctor`; the installed Cursor CLI appears.
- [ ] Check the workspace consent disclosure before a headless Cursor request.
      Cursor may remember consent even with Ducky’s remember checkbox off.
- [ ] Select `/model cursor/composer-2.5` and send a short prompt. Confirm the actual
      provider/model in the answer footer. An unavailable model reports an error.
- [ ] Ask for a multiple-choice question, including a question allowing several
      selections. Chosen labels map to the original options; Esc cancels safely.
- [ ] Request a plan. Reject it with feedback, then review the revised plan.
      Closing the dialog never counts as accepting the plan.
- [ ] Request a small file change. Reject its permission prompt and verify that
      the file stays unchanged. The dialog offers no persistent Allow always.
- [ ] Switch to Plan and request a change. Files stay unchanged.
- [ ] Resume the same ACP chat in Ducky. Its conversation context is preserved.
      Try native takeover; the separate-store limitation is explained without
      opening an unrelated native chat or losing the draft.
- [ ] Repeat question, plan and the native takeover limitation at 80×24. Account quota stays unknown.

Cursor question/plan extensions are covered by offline protocol tests. Live question
verification also requires a model/session that advertises its question tool; the
installed Composer session returned “Tool not found” during the smoke test.
