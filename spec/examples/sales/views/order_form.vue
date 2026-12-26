<template>
  <form-view model="sales:order" name="order_form">
    <group id="main">
      <field name="customer" />
      <field name="quoted_on" />
    </group>
    <tabs>
      <tab id="details">
        <field name="lines" />
      </tab>
    </tabs>
  </form-view>
</template>
