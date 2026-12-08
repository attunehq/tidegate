// What this Tidegate offers, which some pages' controls depend on: whether it sends mail
// (`GET /features`), which budget alerts and the organization's alert address need, whether it
// posts to Slack, which Slack channels need, its GitHub App, which the GitHub page installs and
// connects, and the providers it signs people in with (`GET /auth/providers`).

import { useQuery } from "@tanstack/react-query";
import type { Features } from "../../src/model.ts";
import { run } from "./api.ts";
import { client } from "./client.ts";

/**
 * What this Tidegate offers, or undefined until it says. A deployment's features change only with
 * a deploy, which reloads the page, so they are read once.
 */
function useFeatures(): Features | undefined {
  const features = useQuery({
    queryKey: ["features"],
    queryFn: () => run(client.features()),
    staleTime: Infinity,
  });
  return features.data;
}

/** Whether this Tidegate sends mail, or undefined until it says. */
export function useMailOn(): boolean | undefined {
  return useFeatures()?.mail;
}

/** Whether this Tidegate posts to Slack, or undefined until it says. */
export function useSlackOn(): boolean | undefined {
  return useFeatures()?.slack;
}

/**
 * The slug of this Tidegate's GitHub App, null when it has none, or undefined until it says.
 */
export function useGitHubApp(): string | null | undefined {
  return useFeatures()?.githubApp;
}

/**
 * The providers this Tidegate signs people in with: Google always, GitHub where it is configured.
 * Read once, as a deployment's features are.
 */
export function useSignInProviders() {
  return useQuery({
    queryKey: ["signInProviders"],
    queryFn: () => run(client.signInProviders()),
    staleTime: Infinity,
  });
}
