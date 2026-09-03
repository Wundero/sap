"use client";

import { useState } from "react";

import { Button } from "@sap-admin/ui/components/button";
import { Input } from "@sap-admin/ui/components/input";
import { Label } from "@sap-admin/ui/components/label";
import { useMutation, useQuery } from "@tanstack/react-query";
import { toast } from "sonner";

import { formatDateTime } from "@/lib/format";
import { trpc } from "@/utils/trpc";

export type ConfigField = {
  key: string;
  label: string;
  description: string;
  type: "float" | "int" | "boolean" | "text";
  min?: number;
  max?: number;
  defaultValue: unknown;
};

function coerceValue(field: ConfigField, raw: string): unknown {
  switch (field.type) {
    case "float": {
      let n = Number.parseFloat(raw);
      if (Number.isNaN(n)) n = 0;
      if (field.min !== undefined) n = Math.max(field.min, n);
      if (field.max !== undefined) n = Math.min(field.max, n);
      return n;
    }
    case "int": {
      let n = Number.parseInt(raw, 10);
      if (Number.isNaN(n)) n = 0;
      if (field.min !== undefined) n = Math.max(field.min, n);
      if (field.max !== undefined) n = Math.min(field.max, n);
      return n;
    }
    case "text":
      return raw;
  }
}

function toInputValue(field: ConfigField, value: unknown): string {
  if (value === null || value === undefined) return String(field.defaultValue);
  return String(value);
}

function FieldRow({
  field,
  current,
  onSave,
}: {
  field: ConfigField;
  current: { value: unknown; updatedAt: Date } | undefined;
  onSave: (value: unknown) => void;
}) {
  const [value, setValue] = useState(toInputValue(field, current?.value));

  return (
    <div className="grid gap-2 rounded-lg ring-1 ring-foreground/10 p-4">
      <div>
        <Label htmlFor={field.key} className="text-sm font-medium">
          {field.label}
        </Label>
        <p className="text-xs text-muted-foreground">{field.description}</p>
      </div>

      <div className="flex items-center gap-3">
        {field.type === "boolean" ? (
          <input
            id={field.key}
            type="checkbox"
            checked={value === "true"}
            onChange={(e) => setValue(String(e.target.checked))}
            className="size-4"
          />
        ) : (
          <Input
            id={field.key}
            type={field.type === "text" ? "text" : "number"}
            value={value}
            min={field.min}
            max={field.max}
            step={field.type === "float" ? "0.01" : "1"}
            onChange={(e) => setValue(e.target.value)}
            className="max-w-xs"
          />
        )}

        <Button
          size="sm"
          onClick={() => onSave(field.type === "boolean" ? value === "true" : coerceValue(field, value))}
        >
          Save
        </Button>
      </div>

      <div className="text-xs text-muted-foreground">
        {current
          ? `Last updated ${formatDateTime(current.updatedAt)}`
          : "Not set — default in use"}
      </div>
    </div>
  );
}

export function ConfigForm({
  fields,
}: {
  fields: ConfigField[];
}) {
  const all = useQuery(trpc.config.getAll.queryOptions());

  const setMutation = useMutation({
    ...trpc.config.set.mutationOptions(),
    onSuccess: () => {
      void all.refetch();
      toast.success("Config saved");
    },
    onError: (error) => {
      toast.error(error.message);
    },
  });

  const valueByKey = new Map(
    (all.data ?? []).map((row) => [
      row.key,
      { value: row.value, updatedAt: row.updatedAt },
    ]),
  );

  return (
    <div className="grid gap-3">
      {fields.map((field) => (
        <FieldRow
          key={field.key}
          field={field}
          current={valueByKey.get(field.key)}
          onSave={(value) => setMutation.mutate({ key: field.key, value })}
        />
      ))}
    </div>
  );
}
