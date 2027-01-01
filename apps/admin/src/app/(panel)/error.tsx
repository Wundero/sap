"use client";

import { Alert, AlertDescription, AlertTitle, Button } from "@sam-audio/ui";

export default function PanelError({ reset }: { error: Error; reset: () => void }) {
  return (
    <Alert variant="destructive">
      <AlertTitle>Something went wrong</AlertTitle>
      <AlertDescription className="space-y-2">
        <p>This report could not be displayed. Try loading it again.</p>
        <Button type="button" variant="outline" size="sm" onClick={reset}>
          Try again
        </Button>
      </AlertDescription>
    </Alert>
  );
}
