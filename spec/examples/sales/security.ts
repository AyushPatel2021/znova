import { allow, cond, ctx, defineRole, defineSecurity, modelRef, rule } from "@znova/sdk";

import { Order } from "./models/order.ts";
import { OrderLine } from "./models/order_line.ts";

export const User = defineRole("sales:user", { label: "Salesperson", help: "Creates quotations and follows their own orders", implies: ["contacts:user"] });
export const Manager = defineRole("sales:manager", { label: "Sales manager", help: "Sees and changes every order", implies: [User] });

const Contact = modelRef("contacts:contact");

export default defineSecurity({
  roles: [User, Manager],
  access: [
    allow(Order, User, { read: true, create: true, update: true }),
    allow(OrderLine, User, { read: true, create: true, update: true, delete: true }),
    allow(Order, Manager, { read: true, create: true, update: true, delete: true }),
  ],
  rules: [
    rule(Order, { name: "own_orders", roles: [User], ops: { read: true, update: true }, filter: cond("salesperson", "=", ctx("user")) }),
    rule(Order, { name: "confirmed_kept", ops: { delete: true }, filter: cond("state", "!=", "confirmed") }),
    rule(Contact, { name: "customers_of_company", roles: [User], ops: { read: true }, filter: cond("company.name", "!=", null) }),
  ],
});
