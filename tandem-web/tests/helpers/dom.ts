import { afterAll, beforeAll } from "bun:test";
import { GlobalRegistrator } from "@happy-dom/global-registrator";

export function useDom(): void {
  beforeAll(() => {
    if (typeof globalThis.window === "undefined") GlobalRegistrator.register();
  });
  afterAll(async () => {
    // React still runs work it had scheduled, and that work reads `window`.
    await new Promise((resolve) => setTimeout(resolve, 20));
    if (typeof globalThis.window !== "undefined") await GlobalRegistrator.unregister();
  });
}
