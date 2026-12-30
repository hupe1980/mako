+++
title = "mako"
description = "Open-source MaKo software for German electricity and gas markets. Validate BDEW EDIFACT messages, automate supplier switches and settle Redispatch 2.0."
template = "index.html"

[extra]
faq_title = "Common questions"

[[extra.faq]]
question = "What is MaKo?"
answer = "MaKo, short for Marktkommunikation, is the regulated data exchange between the parties of the German electricity and gas markets: Netzbetreiber, Lieferanten, Messstellenbetreiber and others. The Bundesnetzagentur sets its processes, such as GPKE, GeLi Gas, WiM and MaBiS. The BDEW publishes the EDIFACT formats, which travel over AS4."

[[extra.faq]]
question = "Which market roles does mako support?"
answer = "Netzbetreiber, Lieferant and Messstellenbetreiber for electricity and gas; Energieserviceanbieter, Bilanzkreisverantwortlicher and Einsatzverantwortlicher for electricity; Transportkunde for gas. One installation can serve several roles, each under its own market partner ID."
path = "@/docs/guide/for-utilities.md"
link = "See what each role covers"

[[extra.faq]]
question = "Which BDEW format version does mako use?"
answer = "The one in force on the date of the message. mako carries the dated EDI@Energy profiles side by side, including the release of 1 October 2026, and a running process keeps the format version it started with."
path = "@/docs/compliance/release-lifecycle.md"
link = "How a format change works"

[[extra.faq]]
question = "Can I use the EDIFACT validator on its own?"
answer = "Yes. The browser validator needs no account, and your message stays in the tab. In Rust, add the edi-energy crate. In Python, install makotest."
path = "@/validator.md"
link = "Check a message"

[[extra.faq]]
question = "What does mako cost?"
answer = "Nothing. mako is open source under MIT or Apache 2.0, with no licence fee and no paid edition. You run it on your own infrastructure."

[[extra.faq]]
question = "Is mako ready for production?"
answer = "mako is experimental and pre-1.0: interfaces can change between releases. Test it against your own counterparties before you use it in production."
path = "@/docs/guide/getting-started.md"
link = "Try it with sample data"

[[extra.faq]]
question = "How does mako connect to an ERP system?"
answer = "Your ERP calls REST APIs described in OpenAPI and receives signed CloudEvents by webhook. AI assistants read the same data over MCP."
path = "@/docs/guide/custom-service.md"
link = "Build an integration"

[[extra.faq]]
question = "Can an AI agent send a market message by itself?"
answer = "No. The built-in agents read and propose. A person checks the proposal and sends the answer."
path = "@/docs/services/agentd.md"
link = "How agents are limited"
+++
