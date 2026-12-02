import { usePage } from '@inertiajs/react';
import type { Tenant } from '@/types';

/**
 * The tenant the page belongs to: the one named by the first segment of a tenant URL such as
 * `/acme/dashboard`, or, on a central page such as settings, the tenant the user last visited.
 */
export function useCurrentTenant(): Tenant | null {
    const { url, props } = usePage();
    const tenants = props.tenants ?? [];
    const segment = url.split(/[/?#]/)[1];

    return (
        tenants.find((tenant) => tenant.slug === segment) ??
        tenants.find((tenant) => tenant.slug === props.lastTenant) ??
        tenants[0] ??
        null
    );
}

/** The URL of a page of the tenant, such as `tenantUrl(acme, '/dashboard')`. */
export function tenantUrl(tenant: Tenant | null, path: string): string {
    return tenant ? `/${tenant.slug}${path}` : '/dashboard';
}
