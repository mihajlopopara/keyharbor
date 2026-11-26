// KeyHarbor theme: Aura with the logo's violet as accent, neutral zinc
// surfaces and compact controls. Red is reserved for production and
// destructive actions so it keeps meaning "careful".
import { definePreset } from '@primeuix/themes'
import Aura from '@primeuix/themes/aura'

export const KeyHarborPreset = definePreset(Aura, {
  semantic: {
    primary: {
      50: '{violet.50}',
      100: '{violet.100}',
      200: '{violet.200}',
      300: '{violet.300}',
      400: '{violet.400}',
      500: '{violet.500}',
      600: '{violet.600}',
      700: '{violet.700}',
      800: '{violet.800}',
      900: '{violet.900}',
      950: '{violet.950}',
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
        primary: { color: '{violet.600}', contrastColor: '#ffffff', hoverColor: '{violet.700}', activeColor: '{violet.800}' },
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
        primary: { color: '{violet.400}', contrastColor: '{zinc.950}', hoverColor: '{violet.300}', activeColor: '{violet.200}' },
      },
    },
  },
})
