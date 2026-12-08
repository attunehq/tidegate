import { Link } from "@tanstack/react-router";
import { PageHeader } from "../components/page.tsx";

export default function NotFound() {
  return (
    <PageHeader title="Page not found">
      There's no page at this address. <Link to="/spend">Go to Spend</Link>.
    </PageHeader>
  );
}
