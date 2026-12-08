import { useSearch } from "@tanstack/react-router";
import { extensions } from "#extensions";
import { FrontDoor } from "../components/front-door.tsx";
import { useSignInProviders } from "../lib/features.ts";

/**
 * Where someone who isn't signed in chooses how to sign in: Google, and GitHub when this Tidegate
 * is configured for it, under the build's words for who signs in and with what (`FrontDoor`). Its
 * address is the app's, not the server's (`crates/domain/src/paths.rs`).
 */
export default function SignInPage() {
  const returnTo = useSearch({ from: "/sign-in" }).return_to;
  const providers = useSignInProviders();
  const words = extensions.useSignInWords(providers.data?.providers);
  return (
    <FrontDoor
      action="Continue"
      heading="Sign in to Tidegate"
      providers={providers}
      returnTo={returnTo}
      words={words}
    />
  );
}
