import { describe, expect, test } from "bun:test";
import {
  MAX_LINE_BYTES,
  RequestError,
  parseControlLine,
  parseRunRequest,
} from "../src/protocol.ts";
import { request } from "./helpers.ts";

function refused(line: string, message: RegExp): void {
  expect(() => parseRunRequest(line)).toThrow(RequestError);
  expect(() => parseRunRequest(line)).toThrow(message);
}

describe("run request", () => {
  test("a complete request is read with its defaults", () => {
    const req = parseRunRequest(request());
    expect(req.run_id).toBe("run-1");
    expect(req.role).toBe("coder");
    expect(req.permission_mode).toBe("default");
    expect(req.resume).toBeNull();
    expect(req.output_schema).toBeNull();
    expect(req.write_roots).toEqual(["/work/tree"]);
  });

  test("optional fields are read when given", () => {
    const schema = { type: "object", properties: { summary: { type: "string" } } };
    const req = parseRunRequest(
      request({ resume: "0b9a3c1e-7f2d-4c8a-9e51-2d3f4a5b6c7d", output_schema: schema, permission_mode: "plan" }),
    );
    expect(req.resume).toBe("0b9a3c1e-7f2d-4c8a-9e51-2d3f4a5b6c7d");
    expect(req.output_schema).toEqual(schema);
    expect(req.permission_mode).toBe("plan");
  });

  test("an unknown field is refused, naming it", () => {
    refused(request({ dangerously: true }), /unknown field "dangerously"/);
  });

  test("bypassPermissions and the other unattended modes are refused", () => {
    for (const mode of ["bypassPermissions", "acceptEdits", "auto", "yolo"]) {
      refused(request({ permission_mode: mode }), /permission mode/);
    }
  });

  test("a role with no policy is refused", () => {
    refused(request({ role: "admin" }), /no policy for role "admin"/);
    refused(request({ role: "" }), /no policy for role/);
  });

  test("an unsupported protocol version is refused", () => {
    refused(request({ protocol: 2 }), /unsupported protocol 2/);
    refused(request({ protocol: "1" }), /unsupported protocol/);
  });

  test("a request over 1 MiB is refused before it is parsed", () => {
    refused(request({ prompt: "x".repeat(MAX_LINE_BYTES) }), /larger than 1 MiB/);
  });

  test("a line that is not a JSON object is refused", () => {
    refused("not json", /not JSON/);
    refused("[1,2]", /JSON object/);
    refused("null", /JSON object/);
  });

  test("paths must be absolute and free of control characters", () => {
    refused(request({ cwd: "relative/dir" }), /cwd/);
    refused(request({ claude_path: "claude" }), /claude_path/);
    refused(request({ write_roots: ["../escape"] }), /write_roots/);
    refused(request({ unix_sockets: ["relative.sock"] }), /unix_sockets/);
    refused(request({ unix_sockets: Array(9).fill("/a.sock") }), /unix_sockets/);
    refused(request({ cwd: "/work/\u0000tree" }), /cwd/);
  });

  test("identifiers that could smuggle input are refused", () => {
    refused(request({ run_id: "../../etc" }), /run_id/);
    refused(request({ run_id: "a".repeat(65) }), /run_id/);
    refused(request({ model: "claude; rm -rf /" }), /model/);
    refused(request({ resume: "$(id)" }), /resume/);
  });

  test("required fields and their types are checked", () => {
    const missing = JSON.parse(request()) as Record<string, unknown>;
    delete missing.prompt;
    refused(JSON.stringify(missing), /prompt/);
    refused(request({ prompt: "" }), /prompt/);
    refused(request({ max_turns: 0 }), /max_turns/);
    refused(request({ max_turns: 2.5 }), /max_turns/);
    refused(request({ max_turns: 10_000 }), /max_turns/);
    refused(request({ allowed_tools: "Read" }), /allowed_tools/);
    refused(request({ allowed_tools: [""] }), /allowed_tools/);
    refused(request({ disallowed_tools: Array(300).fill("Read") }), /disallowed_tools/);
    refused(request({ output_schema: [] }), /output_schema/);
  });

  test("a prototype-pollution key is an unknown field", () => {
    refused('{"__proto__": {"admin": true}, "protocol": 1}', /unknown field "__proto__"/);
  });
});

describe("control lines", () => {
  test("each control message is read", () => {
    expect(parseControlLine('{"type":"interrupt"}')).toEqual({ type: "interrupt" });
    expect(parseControlLine('{"type":"close"}')).toEqual({ type: "close" });
    expect(
      parseControlLine('{"type":"permission_reply","request_id":"perm-1","behavior":"deny","message":"no"}'),
    ).toEqual({ type: "permission_reply", request_id: "perm-1", behavior: "deny", message: "no" });
    expect(parseControlLine('{"type":"user_message","text":"also add a test"}')).toEqual({
      type: "user_message",
      text: "also add a test",
    });
  });

  test("an unknown type, an unknown field or a bad behaviour is refused", () => {
    expect(() => parseControlLine('{"type":"shell","cmd":"id"}')).toThrow(/unknown control/);
    expect(() => parseControlLine('{"type":"close","now":true}')).toThrow(/unknown field "now"/);
    expect(() =>
      parseControlLine('{"type":"permission_reply","request_id":"perm-1","behavior":"always"}'),
    ).toThrow(/behavior/);
    expect(() => parseControlLine('{"type":"user_message","text":""}')).toThrow(/text/);
  });

  test("an oversized control line is refused", () => {
    const text = "x".repeat(MAX_LINE_BYTES);
    expect(() => parseControlLine(JSON.stringify({ type: "user_message", text }))).toThrow(/larger than 1 MiB/);
  });
});
