<template>
  <patch view="sales:order_form">
    <add target="lines" place="below">
      <field name="invoices" />
    </add>
    <set target="quoted_on" readonly="" />
  </patch>
</template>
