// The words of the Freigaben list, loaded with it (`useWorte`).

const de = {
  malo: "MaLo-ID",
  suchen: "Suchen",
  alle: "Alle zeigen",
  keineZu: (malo: string) => `Zu ${malo} wartet keine Freigabe.`,
};

const en: typeof de = {
  malo: "MaLo-ID",
  suchen: "Search",
  alle: "Show all",
  keineZu: (malo) => `No approval is waiting for ${malo}.`,
};

export const freigaben = { de, en };
