const { batch } = require("../index.js");
const {
  MESSAGE_TIMEOUT,
  liveSuite,
  nonce,
  waitForObservation,
} = require("./support");

describe("batch objects", () => {
  const env = liveSuite();

  // A handler adds work to the attempt's object, holds a record, and
  // commits. The commit flushes the object before it resolves, and it sends
  // the held record.
  it("flushes the object at a commit and sends the held record", async () => {
    const stream = env.messageStream;
    class Rows {
      rows = [];

      async flush() {
        stream.push({ flushed: [...this.rows] });
      }
    }
    const ROWS = batch(Rows);
    const key = nonce();
    await env.client.subscribe(
      {
        onMessage: async (context, message) => {
          if (message.payload.held) {
            stream.push({ held: message.key });
            return null;
          }
          await context.batch(ROWS, (rows) => {
            rows.rows.push(message.payload.n);
          });
          context.send(env.topic, `${key}-held`, { held: true });
          await context.commit();
          stream.push({ committed: true });
          return null;
        },
      },
      ROWS,
    );

    await env.client.send(env.topic, key, { n: 7 });
    const seen = [];
    const done = () =>
      seen.some((o) => "held" in o) && seen.some((o) => "committed" in o);
    await waitForObservation(
      stream,
      (observation) => seen.push(observation) && done(),
      MESSAGE_TIMEOUT,
    );

    expect(seen[0]).toEqual({ flushed: [7] });
    expect(seen).toContainEqual({ committed: true });
    expect(seen).toContainEqual({ held: `${key}-held` });
  });
});
