<template>
  <board-view model="sales:order" label="Pipeline" group-by="state, salesperson" page="10" lanes="5">
    <field name="number" />
    <field name="customer" />
    <field name="total" />
  </board-view>
</template>
