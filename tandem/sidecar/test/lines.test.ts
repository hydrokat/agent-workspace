import { describe, expect, test } from "bun:test";
import { readLines } from "../src/lines.ts";

function stream(...chunks: string[]): ReadableStream<Uint8Array> {
  const encoder = new TextEncoder();
  return new ReadableStream({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(encoder.encode(chunk));
      controller.close();
    },
  });
}

async function all(source: ReadableStream<Uint8Array>, max = 16): Promise<string[]> {
  const lines: string[] = [];
  const iterator = readLines(source, max);
  for (;;) {
    const next = await iterator.next();
    if (next.done) return lines;
    lines.push(next.value);
  }
}

describe("stdin lines", () => {
  test("lines are split across chunks, and a last line without a newline is kept", async () => {
    expect(await all(stream('{"a":', "1}\n{}\n", "tail"))).toEqual(['{"a":1}', "{}", "tail"]);
  });

  test("CRLF endings and blank lines are dropped", async () => {
    expect(await all(stream("one\r\n\n\ntwo\r\n"))).toEqual(["one", "two"]);
  });

  test("a line over the cap is cut to cap + 1 bytes and the rest of it is skipped", async () => {
    const lines = await all(stream("x".repeat(10), "x".repeat(30), "\nnext\n"), 16);
    expect(lines).toEqual(["x".repeat(17), "next"]);
  });

  test("multi-byte characters split across chunks survive", async () => {
    const bytes = new TextEncoder().encode("héllo\n");
    const source = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(bytes.slice(0, 2));
        controller.enqueue(bytes.slice(2));
        controller.close();
      },
    });
    expect(await all(source)).toEqual(["héllo"]);
  });
});
