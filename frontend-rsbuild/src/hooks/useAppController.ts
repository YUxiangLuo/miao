import { useAppData } from './useAppData'
import { useAppActions } from './useAppActions'
import { useAiAssistant } from './useAiAssistant'

export function useAppController() {
  const data = useAppData()
  const actions = useAppActions(data)
  const ai = useAiAssistant(data)
  return { ...data, ...actions, ai }
}
