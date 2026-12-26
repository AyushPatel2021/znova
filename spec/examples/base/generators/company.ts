import { generator, recipe } from "@znova/sdk";

// Invented companies for the users, contacts and orders of the review scenario to belong to.
export const Companies = generator("base:company", {
  fields: {
    name: recipe.fake("company"),
  },
});
