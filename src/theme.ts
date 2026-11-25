// KeyHarbor theme: Aura with the logo's orange as accent, neutral zinc
// surfaces and compact controls. Red is reserved for production and
// destructive actions so it keeps meaning "careful".
import { definePreset } from '@primeuix/themes'
import Aura from '@primeuix/themes/aura'

export const KeyHarborPreset = definePreset(Aura, {
  semantic: {
    primary: {
      50: '{orange.50}',
      100: '{orange.100}',
      200: '{orange.200}',
      300: '{orange.300}',
      400: '{orange.400}',
      500: '{orange.500}',
      600: '{orange.600}',
      700: '{orange.700}',
      800: '{orange.800}',
      900: '{orange.900}',
      950: '{orange.950}',
    },
    formField: {
      paddingX: '0.5rem',
      paddingY: '0.25rem',
      borderRadius: '5px',
      sm: { fontSize: '0.75rem', paddingX: '0.45rem', paddingY: '0.2rem' },
      lg: { fontSize: '0.875rem', paddingX: '0.6rem', paddingY: '0.4rem' },
    },
    colorScheme: {
      light: {
        surface: {
          0: '#ffffff',
          50: '{zinc.50}',
          100: '{zinc.100}',
          200: '{zinc.200}',
          300: '{zinc.300}',
          400: '{zinc.400}',
          500: '{zinc.500}',
          600: '{zinc.600}',
          700: '{zinc.700}',
          800: '{zinc.800}',
          900: '{zinc.900}',
          950: '{zinc.950}',
        },
        primary: { color: '{orange.600}', contrastColor: '#ffffff', hoverColor: '{orange.700}', activeColor: '{orange.800}' },
      },
      dark: {
        surface: {
          0: '#ffffff',
          50: '{zinc.50}',
          100: '{zinc.100}',
          200: '{zinc.200}',
          300: '{zinc.300}',
          400: '{zinc.400}',
          500: '{zinc.500}',
          600: '{zinc.600}',
          700: '{zinc.700}',
          800: '#2a2a2d',
          900: '#202023',
          950: '#18181a',
        },
        primary: { color: '{orange.400}', contrastColor: '{zinc.950}', hoverColor: '{orange.300}', activeColor: '{orange.200}' },
      },
    },
  },
})
