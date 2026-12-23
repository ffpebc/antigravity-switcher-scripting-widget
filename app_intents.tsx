import { AppIntentManager, AppIntentProtocol, Widget } from "scripting"
import {
  cycleAccountRemote,
  switchAccountRemote,
  syncFromLaptop,
} from "./client"

export const SwitchAccountIntent = AppIntentManager.register({
  name: "SwitchAntigravityAccountIntent",
  protocol: AppIntentProtocol.AppIntent,
  perform: async (params: { accountId: string }) => {
    if (params && typeof params.accountId === "string" && params.accountId.trim()) {
      await switchAccountRemote(params.accountId)
    } else {
      await syncFromLaptop({ force: true })
    }
    Widget.reloadAll()
  },
})

export const CycleAccountIntent = AppIntentManager.register({
  name: "CycleAntigravityAccountIntent",
  protocol: AppIntentProtocol.AppIntent,
  perform: async (_params: undefined) => {
    await cycleAccountRemote()
    Widget.reloadAll()
  },
})

export const RefreshSwitcherIntent = AppIntentManager.register({
  name: "RefreshAntigravitySwitcherIntent",
  protocol: AppIntentProtocol.AppIntent,
  perform: async (_params: undefined) => {
    await syncFromLaptop({ force: true })
    Widget.reloadAll()
  },
})
