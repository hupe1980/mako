// Whether a service is in drift — serving another document or other typed tools
// than the Desk was generated against — as the banner (`Drift.tsx`) last
// found it. Read from the query cache only, so a view can withhold a
// decision without loading the fingerprints itself.

import { skipToken, useQuery } from "@tanstack/react-query";
import type { Service } from "../data/mcp";

/** The first part of the banner's query keys. */
export const DRIFT = "drift";

/** The query the banner fills: whether `service` is in drift, null when it did not say. */
export const driftKey = (service: string) => [DRIFT, service] as const;

/** True while the banner's last check found `service` in drift. */
export function useImDrift(service: Service): boolean {
  return (
    useQuery<boolean | null>({ queryKey: driftKey(service), queryFn: skipToken }).data === true
  );
}
