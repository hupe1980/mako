import { useMutation, useQuery } from "@tanstack/react-query";
import { useNavigate, useSearch } from "@tanstack/react-router";
import { useRolle } from "../app/rollen";
import { api, lesen, RestAbgelehnt, rest } from "../data/api/client";
import { Icon } from "../design/Icon";
import { Angabe, AngabenListe } from "../design/ListDetail";
import { Page } from "../design/Page";
import { Notice, Panel } from "../design/Panel";
import { formatInstantUtc } from "../format/date";
import { formatExactQuantity } from "../format/money";
import { useWorte } from "../i18n";
import { WASSERSTOFF } from "../i18n/ansichten/wasserstoff";

const detail = "/svc/netzbilanzd/api/v1/hydrogen/balances/{id}";

function errorMessage(error: unknown, t: (typeof WASSERSTOFF)["de"]) {
  if (!(error instanceof RestAbgelehnt)) return t.unavailable;
  switch (error.status) {
    case 401:
      return t.signIn;
    case 403:
      return t.denied;
    case 404:
      return t.missing;
    case 409:
      return t.conflict;
    case 413:
      return t.size;
  }
  switch (error.code) {
    case "hydrogen_invalid_encoding":
      return t.encoding;
    case "hydrogen_zero_balance_causer":
      return t.zeroCauser;
    default:
      return t.invalid;
  }
}

export function HydrogenBalanceView() {
  const t = useWorte(WASSERSTOFF);
  const { rolle } = useRolle();
  const { id } = useSearch({ from: "/wasserstoff" });
  const navigate = useNavigate();
  const query = useQuery({
    queryKey: [rolle, "netzbilanzd", "hydrogen-balance", id],
    enabled: !!id,
    queryFn: ({ signal }) => lesen("netzbilanzd", detail, { path: { id: id ?? "" } }, signal),
    retry: false,
  });
  const upload = useMutation({
    mutationFn: async (file: File) => {
      if (file.size > 1_048_576) throw new RestAbgelehnt(413, "hydrogen_file_too_large", t.size);
      const bytes = await file.arrayBuffer();
      let document: string;
      try {
        document = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
      } catch {
        throw new RestAbgelehnt(422, "hydrogen_invalid_encoding", t.encoding);
      }
      return rest(
        "netzbilanzd",
        api.POST("/svc/netzbilanzd/api/v1/hydrogen/balances", { body: { document } }),
      );
    },
    onSuccess: ({ id }) => navigate({ to: "/wasserstoff", search: { id } }),
  });
  const data = query.data;
  const error = upload.error ?? query.error;
  const labels: Readonly<Record<string, string>> = t.labels;
  return (
    <Page width="work" title={t.title} subtitle={t.source}>
      {/* The browser draws a file input in its own language: the label is the
          button, the input stays the control the keyboard reaches. */}
      <label className="squircle inline-flex h-9 w-fit cursor-default items-center gap-1.5 rounded-control bg-accent px-3 text-body text-text-on-accent outline-offset-2 hover:bg-accent-hover has-disabled:opacity-40 has-focus-visible:outline-3 has-focus-visible:outline-accent">
        <Icon name="doc" size={14} />
        {t.importFile}
        <input
          type="file"
          accept=".json,application/json"
          disabled={upload.isPending}
          className="sr-only"
          onChange={(e) => {
            const file = e.currentTarget.files?.[0];
            e.currentTarget.value = "";
            if (file) upload.mutate(file);
          }}
        />
      </label>
      {(upload.isPending || query.isFetching) && (
        <p role="status" className="m-0 text-body text-text-2">
          {t.loading}
        </p>
      )}
      {error && <Notice tone="refusal" title={errorMessage(error, t)} />}
      {data && !error && !upload.isPending && (
        <>
          <Panel className="p-5">
            <AngabenListe>
              <Angabe name={t.account}>{data.balancingData.internalAccount}</Angabe>
              <Angabe name={t.cluster}>{data.balancingData.clusterId}</Angabe>
              <Angabe name={t.document}>{data.message.documentNumber}</Angabe>
              <Angabe name={t.asOf}>{formatInstantUtc(data.balancingData.asOfDate)}</Angabe>
              <Angabe name={t.sender}>{data.parties.sender.partnerCode}</Angabe>
              <Angabe name={t.recipient}>{data.parties.recipient.partnerCode}</Angabe>
            </AngabenListe>
          </Panel>
          {data.balancingData.balancingFigures.map((figure) => (
            <Panel key={figure.quantityType}>
              <details open={figure.quantityType === "BGBalance"}>
                <summary className="cursor-default rounded-panel px-5 py-3 text-headline">
                  {labels[figure.quantityType]}
                </summary>
                <section
                  // biome-ignore lint/a11y/noNoninteractiveTabindex: a box that scrolls sideways must scroll from the keyboard
                  tabIndex={0}
                  aria-label={labels[figure.quantityType]}
                  className="overflow-x-auto"
                >
                  <table className="w-full border-collapse text-body whitespace-nowrap">
                    <thead>
                      <tr className="border-y border-separator">
                        {[t.from, t.to, t.quantity, t.quality, t.designation].map((label) => (
                          <th
                            scope="col"
                            key={label}
                            className={`px-5 py-2 text-caption font-semibold text-text-2 ${label === t.quantity ? "text-right" : "text-left"}`}
                          >
                            {label}
                          </th>
                        ))}
                      </tr>
                    </thead>
                    <tbody>
                      {figure.values.map((v) => (
                        <tr key={v.periodEnd} className="border-b border-separator last:border-b-0">
                          <td className="px-5 py-2">{formatInstantUtc(v.periodStart)}</td>
                          <td className="px-5 py-2">{formatInstantUtc(v.periodEnd)}</td>
                          <td className="px-5 py-2 text-right">
                            {formatExactQuantity(v.quantity)}
                          </td>
                          <td className="px-5 py-2">{labels[v.quality]}</td>
                          <td className="px-5 py-2">{v.helperCauser && labels[v.helperCauser]}</td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </section>
              </details>
            </Panel>
          ))}
        </>
      )}
    </Page>
  );
}
