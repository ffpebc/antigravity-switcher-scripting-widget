// Minimal ambient declarations for iOS Scripting app (`scripting.fun`)
// Used ONLY for local TypeScript type-checking (`tsc --noEmit`). Not bundled into `.scripting`.

declare namespace JSX {
  type Element = any
  interface IntrinsicAttributes {
    key?: string | number
  }
  interface IntrinsicElements {
    [elemName: string]: any
  }
}

declare const Storage: {
  get<T = any>(key: string): T | null
  set(key: string, value: any): void
  remove(key: string): void
}

interface RequestInit {
  method?: string
  headers?: Record<string, string>
  body?: string
  timeout?: number
  handleRedirect?: (res: any) => Promise<any>
}

interface Response {
  ok: boolean
  status: number
  json(): Promise<any>
  text(): Promise<string>
}

declare function fetch(url: string, init?: RequestInit): Promise<Response>

declare module "scripting" {
  export type FunctionComponent<P = any> = (props: P) => any

  export const Button: FunctionComponent<{
    title?: string
    systemImage?: string
    buttonStyle?: string
    disabled?: boolean
    action?: () => any
    intent?: any
    children?: any
  }>
  export const Capsule: FunctionComponent<{ fill?: any; stroke?: any; frame?: any }>
  export const Circle: FunctionComponent<{ fill?: any; stroke?: any; frame?: any }>
  export const RoundedRectangle: FunctionComponent<{ cornerRadius: number; fill?: any; stroke?: any; frame?: any }>
  export const HStack: FunctionComponent<{
    alignment?: string
    spacing?: number
    padding?: any
    frame?: any
    background?: any
    key?: any
    children?: any
  }>
  export const VStack: FunctionComponent<{
    alignment?: string
    spacing?: number
    padding?: any
    frame?: any
    background?: any
    key?: any
    children?: any
  }>
  export const ZStack: FunctionComponent<{
    alignment?: string
    frame?: any
    widgetBackground?: any
    children?: any
  }>
  export const Spacer: FunctionComponent<{ minLength?: number }>
  export const Text: FunctionComponent<{
    font?: any
    fontWeight?: string
    monospacedDigit?: boolean
    foregroundStyle?: any
    lineLimit?: number
    frame?: any
    tag?: any
    key?: any
    children?: any
  }>
  export const Image: FunctionComponent<{
    systemName: string
    font?: any
    fontWeight?: string
    foregroundStyle?: any
  }>
  export const SVG: FunctionComponent<{
    code: string
    resizable?: boolean
    antialiased?: boolean
    interpolation?: string
    frame?: any
    opacity?: number
  }>
  export const List: FunctionComponent<{
    navigationTitle?: string
    navigationBarTitleDisplayMode?: string
    toolbar?: any
    children?: any
  }>
  export const NavigationStack: FunctionComponent<{ children?: any }>
  export const Section: FunctionComponent<{ header?: any; footer?: any; children?: any }>
  export const TextField: FunctionComponent<{
    title: string
    prompt?: string
    value: string
    onChanged: (val: string) => void
  }>
  export const Toggle: FunctionComponent<{
    title: string
    value: boolean
    onChanged: (val: boolean) => void
  }>
  export const Picker: FunctionComponent<{
    title: string
    pickerStyle?: string
    value: string
    onChanged: (val: string) => void
    children?: any
  }>

  export const Navigation: {
    useDismiss(): () => void
    present(element: any): Promise<void>
  }

  export const Script: {
    exit(): void
  }

  export const Widget: {
    family: "systemSmall" | "systemMedium" | "systemLarge" | "systemExtraLarge" | string
    present(element: any, reloadPolicy?: { policy: string; date?: Date }): void
    reloadAll(): void
    preview(options?: { family?: string }): Promise<void>
  }

  export enum AppIntentProtocol {
    AppIntent = "AppIntent",
    LiveActivityIntent = "LiveActivityIntent",
  }

  export const AppIntentManager: {
    register<P = undefined>(config: {
      name: string
      protocol: AppIntentProtocol
      perform: (params: P) => Promise<void>
    }): (params: P) => { __intent: string; params: P }
  }

  export function useState<T>(initial: T | (() => T)): [T, (next: T | ((prev: T) => T)) => void]
}
