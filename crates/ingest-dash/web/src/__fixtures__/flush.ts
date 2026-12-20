/**
 * Lets pending promises settle, such as a stubbed `fetch` and reading its body. How many steps that
 * takes differs between Node versions, so this waits for whole turns of the event loop. It works with
 * fake timers as long as `MessageChannel` is not faked.
 */
export async function settle(): Promise<void> {
  for (let i = 0; i < 5; i++) {
    await new Promise<void>((resolve) => {
      const { port1, port2 } = new MessageChannel();
      port1.onmessage = () => { port1.close(); resolve(); };
      port2.postMessage(null);
    });
  }
}
