// Controlled form with per-field validation errors.

import { useState } from "react";

export type FieldError = { field: string; message: string };

export function useFormState<T extends Record<string, string>>(initial: T) {
  const [values, setValues] = useState(initial);
  const [errors, setErrors] = useState<FieldError[]>([]);

  function set(name: keyof T, value: string) {
    setValues((prev) => ({ ...prev, [name]: value }));
  }

  function validate(rules: Partial<Record<keyof T, (v: string) => string | null>>) {
    const found: FieldError[] = [];
    for (const [name, rule] of Object.entries(rules)) {
      const message = rule?.(values[name as keyof T] as string);
      if (message) found.push({ field: name, message });
    }
    setErrors(found);
    return found.length === 0;
  }

  return { values, errors, set, validate };
}
