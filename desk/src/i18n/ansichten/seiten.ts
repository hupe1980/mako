// The words of a list's paging, loaded with the views that page (`useWorte`).

const de = {
  blaettern: "Liste durchblättern",
  gesamt: (n: string) => `${n} insgesamt`,
};

const en: typeof de = {
  blaettern: "Page through the list",
  gesamt: (n) => `${n} in total`,
};

export const seiten = { de, en };
