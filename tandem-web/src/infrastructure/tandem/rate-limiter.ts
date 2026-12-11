/** Allows `limit` calls per key in any `windowMs` window. In memory: one web server. */
export class RateLimiter {
  private readonly calls = new Map<string, number[]>();

  constructor(
    private readonly limit: number,
    private readonly windowMs: number,
    private readonly now: () => number = Date.now
  ) {}

  take(key: string): boolean {
    const cutoff = this.now() - this.windowMs;
    const recent = (this.calls.get(key) ?? []).filter((at) => at > cutoff);
    const allowed = recent.length < this.limit;
    if (allowed) recent.push(this.now());
    this.calls.set(key, recent);
    return allowed;
  }
}

export const agentControlLimiter = new RateLimiter(30, 10_000);
