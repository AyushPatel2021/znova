import { report } from "@znova/sdk";

/** The quotation as a document: one per order, printed by salespeople. */
export const Quotation = report("sales:quotation", {
  label: "Quotation",
  help: "The quotation of an order, with its lines and terms, as the customer receives it",
  model: "sales:order",
  roles: ["user"],
  records: "one",
  // A quotation has no number yet: the order is numbered when it is confirmed (decisions 7.17).
  filename: "Quotation {customer.name} {quoted_on}",
  customize: ["manager"],
  ai: "never",
});
