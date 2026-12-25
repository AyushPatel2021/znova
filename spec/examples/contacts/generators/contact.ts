import { generator, recipe } from "@znova/sdk";

// Invented people and organisations: names, emails and phone numbers from the fake catalogue only, websites under
// the reserved .example name. A few owners hold most contacts, and some people work for another contact.
export const Contacts = generator("contacts:contact", {
  fields: {
    name: recipe.fake("person.name"),
    kind: recipe.enum({ person: 7, organisation: 3 }),
    email: recipe.fake("email", { null: 0.1 }),
    phone: recipe.fake("phone", { null: 0.25 }),
    website: recipe.pattern("https://contact-{n}.example", { null: 0.6 }),
    company: recipe.pick({ null: 0.3 }),
    owner: recipe.pick({ dist: "zipf", null: 0.2 }),
    parent: recipe.pick({ dist: "zipf", null: 0.7 }),
  },
});
