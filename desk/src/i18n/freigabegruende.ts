// Why a Freigabe waits, one sentence per `grund.code` processd writes. Loaded
// with the queue's data (`src/app/freigabegrund.ts`), so the first paint does
// not carry it. processd's own test holds its codes against this file.

import type { Freigabe } from "../data/gen/processd";

type Code = Freigabe["grund"]["code"];
/** The values processd names beside the code. */
type P = Record<string, string | undefined>;
type Saetze = Record<Code, (p: P) => string>;

const mit = (vor: string, wert: string | undefined, ohne = "") => (wert ? vor + wert : ohne);

export const freigabegruende = {
  de: {
    accept_held: () => "Die Prüfung stimmt zu. Entscheide, ob die Antwort hinausgeht.",
    refusal_held: () => "Die Prüfung lehnt ab. Entscheide, ob die Ablehnung hinausgeht.",
    affiliate_held: (p) =>
      `Der Lieferant${mit(" ", p.supplier)} gehört zum eigenen Unternehmen. Entscheide wie bei jedem anderen.`,
    self_supplier_held: () =>
      "Der Kunde nutzt das Netz selbst. Prüf den Wechsel, bevor du ihn bestätigst.",
    fallback_supply_held: () =>
      "Die Ersatz- oder Grundversorgung braucht deine Freigabe, bevor die Antwort hinausgeht.",
    answer_fact_missing: () => "Die Antwort steht fest, aber eine Angabe fehlt. Trag sie nach.",
    device_master_data_required: () => "Ergänze die Stammdaten der Messlokation für die Antwort.",
    check_undecided: (p) =>
      `Die Prüfung${mit(" nach ", p.ebd)} kommt zu keinem Ergebnis. Entscheide selbst.`,
    inquiry_repeated: () =>
      "Die Antwort des bisherigen Lieferanten liegt vor, reicht der Prüfung aber nicht. Entscheide selbst.",
    inquiry_unexpected: () => "Zu dieser Abmeldung passt keine Rückfrage. Entscheide selbst.",
    quote_requested: (p) =>
      `Erstell ein Angebot${mit(" für ", p.location)}${mit(" an ", p.sender)}.`,
    application_receipt_order_unresolved: () =>
      "Prüf die Eingangszeiten beider Anmeldungen. Die Reihenfolge ist offen.",
    tranche_allocation_missing: () =>
      "Ordne dieser Anmeldung die neue Tranchen-ID zu, bevor du sie bestätigst.",
    tranche_assignment_unresolved: () =>
      "Prüf, welcher Marktlokation die Tranche zum Zuordnungsbeginn gehört und wie groß ihr Anteil ist.",
    tranche_percentage_unresolved: () =>
      "Klär die Tranchengröße, bevor du die bisherigen Lieferanten anfragst.",
    tranche_inquiry_ambiguous: () =>
      "Ordne jede Anfrage der richtigen Tranche zu. Dieser Lieferant hält mehrere Anteile.",
    tranche_notice_roster: () =>
      "Prüf die Anteile aller bisherigen Lieferanten. Für diese gemeinsame Information ist die Übermittlung der Anteile im Format ungeklärt.",
    tranche_competing_registration: () =>
      "Prüf die weitere offene Anmeldung auf dieser Marktlokation, bevor du über die neue Tranche entscheidest.",
    supplier_assignment_ambiguous: () =>
      "Klär, welcher Lieferant zum gewünschten Zuordnungsbeginn zuständig ist, bevor du die Anfrage sendest.",
    supplier_end_unresolved: () =>
      "Prüf das Lieferende des bisherigen Lieferanten und seine Antwort, bevor du die Anmeldung bestätigst.",
    assignment_end_missing: () => "In der Anfrage fehlt das Ende der Zuordnung. Klär es zuerst.",
    default_operator_choice: () =>
      "Entscheide, ob der grundzuständige Messstellenbetreiber übernimmt oder der bisherige weitermacht.",
    process_date_missing: () => "In der Nachricht fehlt das Datum der Zuordnung.",
    meter_location_missing: (p) =>
      `In der Nachricht fehlt die Messlokation${mit(". Genannt ist Zähler ", p.device)}.`,
    assignment_revocation: (p) =>
      `Der Messstellenbetreiber nimmt seine Zuordnung${mit(" zum ", p.date)} zurück.`,
    notice_period_missing: () => "Für die Ablehnung fehlt die Kündigungsfrist. Trag sie nach.",
    no_check_rule: () =>
      "Für diese Nachricht gibt es keine automatische Prüfung. Entscheide selbst.",
    order_mode_missing: () => "Die Bestellung sagt nicht, ob sie einmalig ist oder ein Abo.",
    binding_period_missing: () => "Die Bestellung nennt keine Bindungsfrist des Angebots.",
    product_unknown: (p) => `Das Messprodukt${mit(" ", p.product)} steht nicht in der Codeliste.`,
    device_capability_unknown: (p) =>
      `Offen ist, ob die eingebauten Zähler das Messprodukt${mit(" ", p.product)} liefern.`,
    product_offer_unrecorded: (p) =>
      `Offen ist, ob du das Messprodukt${mit(" ", p.product)} anbietest.`,
    product_optional: (p) =>
      `Das Messprodukt${mit(" ", p.product)} ist freiwillig. Entscheide, ob du es anbietest.`,
    operator_assignment_unknown: () =>
      "Offen ist, wer die Messstelle im gewünschten Zeitraum betreibt.",
    end_date_missing: () => "In der Abbestellung fehlt das Enddatum.",
    subscription_start_unknown: () => "Der Beginn des Abos ist nicht bekannt.",
    value_offer_due: (p) =>
      `Alle Prüfungen bestanden. Erstell ein Angebot für das Messprodukt${mit(" ", p.product)}.`,
  } satisfies Saetze as Saetze,
  en: {
    accept_held: () => "The check agrees. Decide whether the answer goes out.",
    refusal_held: () => "The check refuses. Decide whether the refusal goes out.",
    affiliate_held: (p) =>
      `Supplier${mit(" ", p.supplier)} belongs to your own company. Decide as you would for any other.`,
    self_supplier_held: () =>
      "The customer uses the grid in its own name. Check the switch before you confirm it.",
    fallback_supply_held: () =>
      "Fallback or basic supply needs your approval before the answer is sent.",
    answer_fact_missing: () => "The answer is decided, but a detail is missing. Add it.",
    device_master_data_required: () =>
      "Add the master data of the metering location for the answer.",
    check_undecided: (p) =>
      `The check${mit(" under ", p.ebd)} reaches no result. Decide it yourself.`,
    inquiry_repeated: () =>
      "The incumbent supplier has answered, but the check needs more. Decide it yourself.",
    inquiry_unexpected: () => "No inquiry fits this deregistration. Decide it yourself.",
    quote_requested: (p) => `Prepare an offer${mit(" for ", p.location)}${mit(" to ", p.sender)}.`,
    application_receipt_order_unresolved: () =>
      "Check when both registrations arrived. Their order is open.",
    tranche_allocation_missing: () =>
      "Assign the new Tranche ID to this registration before you confirm it.",
    tranche_assignment_unresolved: () =>
      "Check which Marktlokation the Tranche belongs to on the start date, and its share.",
    tranche_percentage_unresolved: () =>
      "Clarify the size of the Tranche before you ask the incumbent suppliers.",
    tranche_inquiry_ambiguous: () =>
      "Match each inquiry to its Tranche. This supplier holds several shares.",
    tranche_notice_roster: () =>
      "Check the shares of all incumbent suppliers. How the format carries the shares of this joint notice is unresolved.",
    tranche_competing_registration: () =>
      "Check the other open registration on this Marktlokation before you decide on the new Tranche.",
    supplier_assignment_ambiguous: () =>
      "Identify the incumbent supplier on the requested start date before you send the inquiry.",
    supplier_end_unresolved: () =>
      "Check the incumbent supplier’s end date and its reply before you confirm the registration.",
    assignment_end_missing: () => "The request lacks the end of the assignment. Clarify it first.",
    default_operator_choice: () =>
      "Decide whether the default metering operator takes over or the current one carries on.",
    process_date_missing: () => "The message lacks the date of the assignment.",
    meter_location_missing: (p) =>
      `The message lacks the metering location${mit(". It names meter ", p.device)}.`,
    assignment_revocation: (p) =>
      `The metering operator withdraws its assignment${mit(" as of ", p.date)}.`,
    notice_period_missing: () => "The refusal needs the notice period. Add it.",
    no_check_rule: () => "No automatic check exists for this message. Decide it yourself.",
    order_mode_missing: () => "The order does not say whether it is one-off or a subscription.",
    binding_period_missing: () => "The order names no binding period of the offer.",
    product_unknown: (p) => `Metering product${mit(" ", p.product)} is not in the code list.`,
    device_capability_unknown: (p) =>
      `It is open whether the installed meters deliver metering product${mit(" ", p.product)}.`,
    product_offer_unrecorded: (p) =>
      `It is open whether you offer metering product${mit(" ", p.product)}.`,
    product_optional: (p) =>
      `Metering product${mit(" ", p.product)} is optional. Decide whether you offer it.`,
    operator_assignment_unknown: () =>
      "It is open who operates the metering point in the requested period.",
    end_date_missing: () => "The cancellation lacks its end date.",
    subscription_start_unknown: () => "The start of the subscription is not known.",
    value_offer_due: (p) =>
      `All checks passed. Prepare an offer for metering product${mit(" ", p.product)}.`,
  } satisfies Saetze as Saetze,
};
