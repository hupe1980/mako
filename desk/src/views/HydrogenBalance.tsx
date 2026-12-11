import { useMutation, useQuery } from "@tanstack/react-query";
import { useNavigate, useSearch } from "@tanstack/react-router";
import { useRolle } from "../app/rollen";
import { api, lesen, RestAbgelehnt, rest } from "../data/api/client";
import { Page } from "../design/Page";
import { formatInstantUtc } from "../format/date";
import { formatExactQuantity } from "../format/money";
import { useT } from "../i18n";

const detail = "/svc/netzbilanzd/api/v1/hydrogen/balances/{id}";

function errorMessage(error: unknown, t: ReturnType<typeof useT>["hydrogen"]) {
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
  const t = useT().hydrogen;
  const { rolle } = useRolle();
  const { id } = useSearch({ from: "/wasserstoff" });
  const navigate = useNavigate();
  const query = useQuery({
    queryKey: [rolle, "hydrogen-balance", id],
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
      <label className="flex flex-col gap-2">
        {t.importFile}
        <input
          type="file"
          accept=".json,application/json"
          disabled={upload.isPending}
          onChange={(e) => {
            const file = e.currentTarget.files?.[0];
            e.currentTarget.value = "";
            if (file) upload.mutate(file);
          }}
        />
      </label>
      {(upload.isPending || query.isFetching) && <p role="status">{t.loading}</p>}
      {error && <p role="alert">{errorMessage(error, t)}</p>}
      {data && !error && !upload.isPending && (
        <>
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1">
            <dt>{t.account}</dt>
            <dd>{data.balancingData.internalAccount}</dd>
            <dt>{t.cluster}</dt>
            <dd>{data.balancingData.clusterId}</dd>
            <dt>{t.document}</dt>
            <dd>{data.message.documentNumber}</dd>
            <dt>{t.asOf}</dt>
            <dd>{formatInstantUtc(data.balancingData.asOfDate)}</dd>
            <dt>{t.sender}</dt>
            <dd>{data.parties.sender.partnerCode}</dd>
            <dt>{t.recipient}</dt>
            <dd>{data.parties.recipient.partnerCode}</dd>
          </dl>
          {data.balancingData.balancingFigures.map((figure) => (
            <details key={figure.quantityType} open={figure.quantityType === "BGBalance"}>
              <summary>{labels[figure.quantityType]}</summary>
              <div className="overflow-x-auto">
                <table className="w-full text-start tabular-nums">
                  <thead>
                    <tr>
                      {[t.from, t.to, t.quantity, t.quality, t.designation].map((label) => (
                        <th scope="col" key={label}>
                          {label}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {figure.values.map((v) => (
                      <tr key={v.periodEnd}>
                        <td>{formatInstantUtc(v.periodStart)}</td>
                        <td>{formatInstantUtc(v.periodEnd)}</td>
                        <td>{formatExactQuantity(v.quantity)}</td>
                        <td>{labels[v.quality]}</td>
                        <td>{v.helperCauser && labels[v.helperCauser]}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </details>
          ))}
        </>
      )}
    </Page>
  );
}
