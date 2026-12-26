import { generator, recipe } from "@znova/sdk";

// Generated users have no password, so none of them can sign in: they exist to own, assign and author records.
// Their name and login come from one invented person, the login at demo.invalid.
export const Users = generator("base:user", {
  fields: {
    name: recipe.fake("person.name"),
    login: recipe.fake("email"),
    active: recipe.bool(0.95),
    company: recipe.pick({ dist: "zipf", null: 0.1 }),
  },
});
