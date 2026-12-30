// The words of a step a person takes on an order (`views/SendeSchritt.tsx`).

const de = {
  sendet: "Wird gesendet …",
  abgelehnt: "Nicht angenommen",
  unklar: "Unklar, ob das angekommen ist",
  unklarText:
    "Der Stand ist neu geladen. Wartet der Auftrag noch auf diesen Schritt, sende dasselbe noch einmal. Es zählt nur einmal.",
};

const en: typeof de = {
  sendet: "Sending …",
  abgelehnt: "Not accepted",
  unklar: "Unclear whether this arrived",
  unklarText:
    "The order has been reloaded. If it still waits for this step, send the same again. It counts once.",
};

export const SCHRITT = { de, en };
