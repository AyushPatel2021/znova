import { mail } from "@znova/sdk";

/** The quotation, mailed to the customer by the `send_quote` action of orders. */
export const QuoteSent = mail("sales:quote_sent", {
  label: "Quotation sent",
  help: "Mails the quotation to the customer, from the company's address",
  model: "sales:order",
  records: "one",
  stream: "transactional",
  to: "customer.email",
  replies: "recipients",
  roles: ["user"],
  extra: ["manager"],
  subject: "Quotation {number}",
  reads: ["number", "customer.name", "quoted_on", "total", "terms"],
  expires: "48h",
  ai: "confirm",
});
