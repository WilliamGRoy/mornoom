#let data = json(sys.inputs.at("data_file", default: "payload.json"))

#let company_name = data.at("companyName", default: "Unknown Entity")
#let company_num  = data.at("companyNumber", default: "N/A")
#let export_id    = data.at("exportId", default: "unassigned")
#let score        = float(data.at("pprScore100", default: 0.0))

#let risk_band(s) = {
  if s >= 70.0 {
    ("CRITICAL", rgb("#991b1b"), rgb("#fee2e2"))
  } else if s >= 40.0 {
    ("HIGH", rgb("#9a3412"), rgb("#ffedd5"))
  } else if s >= 15.0 {
    ("MEDIUM", rgb("#854d0e"), rgb("#fef9c3"))
  } else {
    ("LOW", rgb("#166534"), rgb("#dcfce7"))
  }
}

#let (band_label, band_fg, band_bg) = risk_band(score)

#set document(
  title: "Corporate Risk Dossier — " + company_name + " (" + company_num + ")",
  author: "mornoom Corporate Risk Graph",
)

#set text(
  font: ("Inter", "Liberation Sans", "New Computer Modern"),
  size: 9.5pt,
  fill: rgb("#0f172a"),
)

#set page(
  paper: "a4",
  margin: (top: 22mm, bottom: 20mm, left: 16mm, right: 16mm),
  header: [
    #set text(size: 8pt, fill: rgb("#64748b"))
    #grid(
      columns: (1fr, auto),
      [mornoom — UK Corporate Risk Dossier],
      [#company_num | Export `#export_id`],
    )
    #v(-4pt)
    #line(length: 100%, stroke: 0.5pt + rgb("#cbd5e1"))
  ],
  footer: [
    #line(length: 100%, stroke: 0.5pt + rgb("#cbd5e1"))
    #v(-2pt)
    #set text(size: 7.5pt, fill: rgb("#64748b"))
    #grid(
      columns: (1fr, auto),
      [Contains public sector information licensed under the Open Government Licence v3.0.],
      context [Page #counter(page).display("1 of 1", both: true)],
    )
  ],
)

// Title Banner
#block(
  width: 100%,
  fill: rgb("#f8fafc"),
  stroke: 0.75pt + rgb("#cbd5e1"),
  radius: 4pt,
  inset: 12pt,
)[
  #grid(
    columns: (1fr, auto),
    gutter: 10pt,
    [
      #text(size: 16pt, weight: "bold", fill: rgb("#0f172a"))[#company_name]
      #v(2pt)
      #text(size: 9.5pt, fill: rgb("#475569"))[
        Company Number: *#company_num*
        #h(10pt)
        Status: *#data.at("companyStatus", default: "Unknown")*
        #if data.at("postcode", default: none) != none [
          #h(10pt)
          Postcode: *#data.postcode*
        ]
      ]
    ],
    align(right + horizon)[
      #box(
        fill: band_bg,
        stroke: 0.75pt + band_fg,
        radius: 3pt,
        inset: (x: 10pt, y: 6pt),
      )[
        #align(center)[
          #text(size: 8pt, weight: "bold", fill: band_fg)[#band_label RISK] \
          #text(size: 15pt, weight: "bold", fill: band_fg)[#calc.round(score, digits: 1) / 100]
        ]
      ]
    ],
  )
]

#v(8pt)

// KPI Summary Strip
#let kpi(label, value) = block(
  width: 100%,
  fill: white,
  stroke: 0.5pt + rgb("#e2e8f0"),
  radius: 3pt,
  inset: 8pt,
)[
  #text(size: 7.5pt, fill: rgb("#64748b"), weight: "bold")[#upper(label)] \
  #v(2pt)
  #text(size: 12pt, weight: "bold", fill: rgb("#0f172a"))[#value]
]

#let contributors = data.at("contributors", default: ())
#let chains       = data.at("phoenixChains", default: ())
#let entities     = data.at("entities", default: ())

#grid(
  columns: (1fr, 1fr, 1fr, 1fr),
  gutter: 8pt,
  kpi("Traversal Depth", str(data.at("maxHops", default: 2)) + " hops"),
  kpi("Subgraph Size", str(data.at("nodeCount", default: 0)) + " nodes / " + str(data.at("edgeCount", default: 0)) + " edges"),
  kpi("Risk Contributors", str(contributors.len())),
  kpi("Phoenix Chains", str(chains.len())),
)

#v(12pt)

// Section 1: PPR Risk Contributors
#text(size: 11.5pt, weight: "bold", fill: rgb("#0f172a"))[1. Top 6-Hop PPR Risk Contributors]
#v(4pt)
#if contributors.len() == 0 [
  #text(fill: rgb("#64748b"))[No high-risk seed contributors (sanctioned, disqualified, or insolvent) found within the requested traversal horizon.]
] else [
  #table(
    columns: (auto, 1.5fr, auto, auto, 2fr),
    inset: 6pt,
    align: (left, left, center, right, left),
    stroke: 0.5pt + rgb("#cbd5e1"),
    fill: (_, y) => if y == 0 { rgb("#f1f5f9") } else { none },
    table.header(
      [*Seed ID*], [*Entity*], [*Hops*], [*Share*], [*Diffusion Path*],
    ),
    ..contributors.map(c => (
      [#c.at("seedNodeId", default: "")],
      [#c.at("seedLabel", default: "Unknown")],
      [#c.at("hops", default: 0)],
      [#calc.round(float(c.at("sharePct", default: 0.0)), digits: 1)%],
      [#text(size: 8.5pt)[#c.at("pathSummary", default: "")]],
    )).flatten()
  )
]

#v(12pt)

// Section 2: Phoenix Chain Detection
#text(size: 11.5pt, weight: "bold", fill: rgb("#0f172a"))[2. Phoenix Chain Continuity Signals]
#v(4pt)
#if chains.len() == 0 [
  #text(fill: rgb("#64748b"))[No insolvent-to-active phoenix continuity chains detected for this query.]
] else [
  #table(
    columns: (1.4fr, auto, auto, 2.2fr),
    inset: 6pt,
    align: (left, center, right, left),
    stroke: 0.5pt + rgb("#cbd5e1"),
    fill: (_, y) => if y == 0 { rgb("#f1f5f9") } else { none },
    table.header(
      [*Insolvent Ancestor*], [*Hops*], [*Score*], [*Chain Path & Flags*],
    ),
    ..chains.map(ch => (
      [#ch.at("ancestorLabel", default: "Unknown")],
      [#ch.at("hops", default: 0)],
      [#calc.round(float(ch.at("boostedScore", default: 0.0)), digits: 2)],
      [#text(size: 8.5pt)[#ch.at("pathSummary", default: "")]],
    )).flatten()
  )
]

#v(12pt)

// Section 3: Subgraph Entities & ECCTA IDV Status
#text(size: 11.5pt, weight: "bold", fill: rgb("#0f172a"))[3. Key Entities & ECCTA Identity Verification (IDV)]
#v(4pt)
#if entities.len() == 0 [
  #text(fill: rgb("#64748b"))[No entity rows included in export payload.]
] else [
  #table(
    columns: (auto, 1.8fr, auto, auto, auto),
    inset: 6pt,
    align: (left, left, left, left, right),
    stroke: 0.5pt + rgb("#cbd5e1"),
    fill: (_, y) => if y == 0 { rgb("#f1f5f9") } else { none },
    table.header(
      [*Type*], [*Name / Key*], [*Risk Flags*], [*ECCTA IDV*], [*PPR*],
    ),
    ..entities.map(e => (
      [#e.at("kind", default: "")],
      [#e.at("label", default: "")],
      [#text(size: 8.5pt)[#e.at("flagsSummary", default: "None")]],
      [#text(size: 8.5pt)[#e.at("idvState", default: "—")]],
      [#calc.round(float(e.at("pprScore100", default: 0.0)), digits: 1)],
    )).flatten()
  )
]

#v(14pt)

// Section 4: Provenance & Audit Metadata
#block(
  width: 100%,
  fill: rgb("#f8fafc"),
  stroke: 0.5pt + rgb("#cbd5e1"),
  radius: 3pt,
  inset: 9pt,
)[
  #text(size: 8.5pt, weight: "bold", fill: rgb("#334155"))[Provenance & Audit Verification]
  #v(3pt)
  #set text(size: 8pt, fill: rgb("#475569"))
  Export ID: `#export_id` #h(12pt)
  Generated (UTC): `#data.at("generatedAtUtc", default: "")` \
  PDF Standard: `PDF/#upper(data.at("pdfStandard", default: "a-2u"))` #h(12pt)
  CSR Watermark: `#data.at("snapshotWatermark", default: 0)` #h(12pt)
  Delta Seq: `#data.at("deltaSeq", default: 0)` \
  Verify the exact SHA-256 digest of this PDF against `dossier_export_audit.pdf_sha256` or the `X-Mornoom-Sha256` response header.
]