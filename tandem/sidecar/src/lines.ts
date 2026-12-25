const NEWLINE = 0x0a;

function concat(parts: Uint8Array[], length: number): Uint8Array {
  const out = new Uint8Array(length);
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

/**
 * Reads newline-delimited lines from `source`, holding at most `maxBytes + 1`
 * bytes of any one line: a longer line is cut there, so the parser refuses it
 * as too large, and the rest of it is skipped. Blank lines are dropped.
 */
export async function* readLines(source: ReadableStream<Uint8Array>, maxBytes: number): AsyncGenerator<string, void> {
  const decoder = new TextDecoder();
  let parts: Uint8Array[] = [];
  let length = 0;
  let skipping = false;

  const take = (): string | null => {
    const bytes = concat(parts, length);
    parts = [];
    length = 0;
    const line = decoder.decode(bytes).replace(/\r$/, "");
    return line.length > 0 ? line : null;
  };

  const keep = (chunk: Uint8Array): void => {
    if (skipping) return;
    const room = maxBytes + 1 - length;
    if (chunk.length >= room) {
      parts.push(chunk.subarray(0, room));
      length += room;
      skipping = true;
    } else {
      parts.push(chunk);
      length += chunk.length;
    }
  };

  const reader = source.getReader();
  try {
    for (;;) {
      const { value, done } = await reader.read();
      if (done) break;
      let start = 0;
      for (let i = 0; i < value.length; i++) {
        if (value[i] !== NEWLINE) continue;
        keep(value.subarray(start, i));
        start = i + 1;
        skipping = false;
        const line = take();
        if (line !== null) yield line;
      }
      keep(value.subarray(start));
    }
    const last = take();
    if (last !== null) yield last;
  } finally {
    reader.releaseLock();
  }
}
