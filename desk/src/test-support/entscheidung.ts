import { fireEvent, screen, waitFor } from "@testing-library/react";
import { expect } from "vitest";
import type { Probe } from "../data/probe";

/** Wait for the current choice's rehearsal before submitting. */
export async function entscheide(name: "Ablehnen" | "Freigeben") {
  const button = screen.getByRole<HTMLButtonElement>("button", { name });
  await waitFor(() => expect(button.disabled).toBe(false));
  fireEvent.click(button);
}

export const ambiguousSelection: NonNullable<Probe["selection"]> = {
  code: "market_reference_ambiguous",
  open_references: ["INQUIRY-1", "INQUIRY-2"].map((transaction) => ({
    document: "00055168",
    transaction,
    direction: "inbound",
    sender: { id: "9905550000005", role: "MSB" },
    receiver: { id: "9900357000004", role: "MSB" },
    pruefidentifikator: "55168",
  })),
};
