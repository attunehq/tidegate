import type { Tenant } from "../lib/tenant.ts";
import { Field, useFieldControl } from "./ui/field.tsx";

/**
 * The organization an agent acts in, on its consent page (`app/authorize.tsx`): the community
 * build's, which names the person's, since a Tidegate holds one, and offers no other
 * (`lib/extensions.ts`).
 */
export function AgentOrganization({ value }: { readonly value: Tenant }) {
  return (
    <Field label="Organization">
      <Named name={value.name} />
    </Field>
  );
}

/** A name the field's label names, as it would a control. */
function Named({ name }: { readonly name: string }) {
  const control = useFieldControl();
  return (
    <output className="font-medium" id={control?.id}>
      {name}
    </output>
  );
}
