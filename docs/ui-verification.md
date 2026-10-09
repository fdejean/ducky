# Image paste, cursor and spacing verification

Use the updated Ducky binary in a local desktop terminal. These checks are manual;
the automated suite uses isolated clipboard and provider fixtures.

## Images

- [ ] Copy an image or screenshot to the desktop clipboard. In Ducky, press
      **Ctrl+V**. An image attachment appears in the draft without sending it.
- [ ] Add a question about the image and send it. The provider describes something
      visible in the image, rather than merely acknowledging a filename.
- [ ] Paste an image, undo with **Ctrl+Z**, then send ordinary text. The removed
      image is not included. **Ctrl+Y** restores the attachment before sending.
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
