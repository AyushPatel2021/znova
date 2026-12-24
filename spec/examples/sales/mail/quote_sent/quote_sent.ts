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
  // A quotation has no number yet: the order is numbered when it is confirmed (decisions 7.17).
  subject: "Quotation of {quoted_on}",
  reads: ["customer.name", "quoted_on", "total", "terms"],
  expires: "48h",
  ai: "confirm",
});
