import { generator, recipe } from "@znova/sdk";

// Tag names are unique, so they number the item: Tag 0001, Tag 0002, ...
export const Tags = generator("contacts:tag", {
  fields: {
    name: recipe.pattern("Tag {n:4}"),
    color: recipe.int(0, 11),
  },
});
