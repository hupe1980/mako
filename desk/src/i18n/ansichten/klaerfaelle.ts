// The words of the Klärfälle list, loaded with it (`useWorte`).

const de = {
  untertitel: "Abgelehnte und gescheiterte Nachrichten. Oben steht, was zuerst fällig ist.",
  gruppen: "Häufigste Ursachen",
  gruppenText: "Viele Fälle mit derselben Ursache haben oft einen Grund.",
  ohnePartner: "Ohne Marktpartner",
  liste: "Offene Klärfälle",
  leer: "Kein Klärfall offen.",
  leerFilter: "Hier ist kein Klärfall offen.",
  fehler: "Die Klärfälle ließen sich nicht lesen.",
  nur: (was: string) => `Nur: ${was}`,
  alle: "Alle zeigen",
  keineFrist: "keine Frist",
};

const en: typeof de = {
  untertitel: "Refused and failed messages. What is due first is at the top.",
  gruppen: "Most frequent causes",
  gruppenText: "Many cases with the same cause often have one reason.",
  ohnePartner: "Without a market partner",
  liste: "Open Klärfälle",
  leer: "No Klärfall is open.",
  leerFilter: "No Klärfall is open here.",
  fehler: "The Klärfälle could not be read.",
  nur: (was) => `Only: ${was}`,
  alle: "Show all",
  keineFrist: "no deadline",
};

export const klaerfaelle = { de, en };
