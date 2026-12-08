import type { ErrorComponentProps } from "@tanstack/react-router";
import { ErrorMessage, PageHeader } from "../components/page.tsx";
import { Button } from "../components/ui/button.tsx";

/** A page that threw while it drew. */
export default function PageError({ error, reset }: ErrorComponentProps) {
  return (
    <>
      <PageHeader action={<Button onClick={reset}>Try again</Button>} title="Something went wrong">
        This page couldn't be loaded.
      </PageHeader>
      <ErrorMessage error={error instanceof Error ? error : new Error(String(error))} />
    </>
  );
}
