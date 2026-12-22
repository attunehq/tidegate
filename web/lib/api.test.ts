import { Effect, Schema } from "effect";
import { beforeAll, describe as group, expect, it, vi } from "vitest";
import { SpendQuery, TenantId } from "../../src/model.ts";
import { describe, makeClient } from "./api.ts";

// Effect's fetch client reads the global `fetch` once, so one stand-in for it stays for the file,
// answering each request as the test running sets.
let answer: () => Promise<Response> = () => Promise.reject(new Error("no answer set"));
beforeAll(() => {
  vi.stubGlobal("fetch", () => answer());
  return () => vi.unstubAllGlobals();
});

/**
 * What the page says when a call fails, as the client the pages use decodes the failure from a
 * `fetch` that answers, or fails, as `answering` does.
 */
async function described(answering: () => Promise<Response>): Promise<string> {
  answer = answering;
  const client = makeClient("http://tidegate.test", () => "token");
  const tenant = Schema.decodeUnknownSync(TenantId)("org_test");
  const error = await Effect.runPromise(
    client.tenant
      .spend({
        params: { tenant },
        payload: SpendQuery.make({ boundaries: [0, 1], filter: {}, groupBy: [] }),
      })
      .pipe(Effect.flip),
  );
  return describe(error);
}

/** An answer of `status` whose body is the error envelope `envelope`. */
const answering = (status: number, envelope: object) => () =>
  Promise.resolve(
    new Response(JSON.stringify(envelope), {
      status,
      headers: { "content-type": "application/json" },
    }),
  );

group("describe", () => {
  it("names an error the call declares by its own tag", async () => {
    expect(
      await described(answering(403, { _tag: "Forbidden", message: "only an admin may" })),
    ).toBe("You don't have permission to do that in this organization.");
  });

  it("gives the deployment's reason when its admission policy refuses the call", async () => {
    expect(
      await described(
        answering(403, {
          _tag: "NotAdmitted",
          message: "This organization is read-only during maintenance.",
          code: "maintenance",
        }),
      ),
    ).toBe("This organization is read-only during maintenance.");
    expect(
      await described(
        answering(503, {
          _tag: "Unavailable",
          message: "Too many calls are in flight.",
          code: null,
          retryAfter: 7,
        }),
      ),
    ).toBe("Too many calls are in flight. Try again in 7 seconds.");
  });

  it("says when to try again when Tidegate, or the person's own requests, are too many", async () => {
    expect(
      await described(
        answering(503, {
          _tag: "Unavailable",
          message: "Tidegate couldn't reach its database to answer this call.",
          code: "database_unavailable",
          retryAfter: 1,
        }),
      ),
    ).toBe("Tidegate couldn't reach its database to answer this call. Try again in 1 second.");
    expect(
      await described(
        answering(429, {
          _tag: "TooManyRequests",
          message: "too many of this caller's calls are in flight to serve this one in time",
          retryAfter: 3,
        }),
      ),
    ).toBe("Too many requests at once. Try again in 3 seconds.");
  });

  it("says how to narrow a spend report too large to answer", async () => {
    expect(
      await described(
        answering(422, { _tag: "SpendReportTooLarge", message: "too large", maxBytes: 1 }),
      ),
    ).toBe(
      "This report is too large to show. Choose a shorter range, longer periods, a filter, or a different grouping.",
    );
  });

  it("says the server failed, not that it was unreachable, for a server error's envelope", async () => {
    for (const [status, tag] of [
      [500, "Internal"],
      [502, "BadGateway"],
    ] as const) {
      expect(await described(answering(status, { _tag: tag, message: "x" }))).toBe(
        "Something went wrong on the server. Try again in a moment.",
      );
    }
  });

  it("says the server refused the page's request for an envelope the call doesn't declare", async () => {
    expect(await described(answering(400, { _tag: "BadRequest", message: "body.x: no" }))).toBe(
      "That request wasn't accepted. Reload the page to get the latest version.",
    );
  });

  it("says Tidegate couldn't be reached when nothing answers", async () => {
    expect(await described(() => Promise.reject(new TypeError("fetch failed")))).toBe(
      "Couldn't reach Tidegate. Check your connection and try again.",
    );
  });
});
