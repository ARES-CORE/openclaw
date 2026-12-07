# OpenClaw: runs after upstream pooler.exs (which creates the tenant) and makes the tenant refuse
# client connections without TLS. Idempotent: an existing tenant is updated only when needed.
{:ok, _} = Application.ensure_all_started(:supavisor)

external_id = System.get_env("POOLER_TENANT_ID")

case Supavisor.Tenants.get_tenant_by_external_id(external_id) do
  nil ->
    raise "pooler tenant #{external_id} does not exist"

  %{enforce_ssl: true} ->
    :ok

  tenant ->
    {:ok, _} = Supavisor.Tenants.update_tenant(tenant, %{"enforce_ssl" => true})
end
